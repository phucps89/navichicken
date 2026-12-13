import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { ColumnMeta_Serialize, FindMatch, FindPart, IpcValue } from "@/ipc/bindings";
import { setMacForTests } from "@/lib/shortcuts";
import { renderWithProviders } from "@/test/render";
import { scrolledTo } from "@/test/gridCalls";
import { type GridSource, ResultGrid } from "./ResultGrid";
import { FIND_DEBOUNCE_MS } from "./useGridFind";

const t = i18n.getFixedT("en");

const col = (name: string): ColumnMeta_Serialize => ({
  name,
  db_type: "VARCHAR",
  nullable: true,
  is_primary_key: name === "id",
  source_table: null,
  source_column: name,
});

const ROWS: IpcValue[][] = Array.from({ length: 5 }, (_, i) => [
  { t: "int", v: i + 1 },
  { t: "text", v: `tên ${i + 1}` },
]);

function source(findParts: FindPart[] | undefined): GridSource {
  return {
    key: "r1",
    columns: [col("id"), col("tên")],
    rowCount: ROWS.length,
    row: (i) => ROWS[i],
    requestRows: () => undefined,
    fetchFull: () => Promise.reject(new Error("unused")),
    findParts,
  };
}

interface FindCall {
  parts: FindPart[];
  query: { text: string; match_case: boolean; column: number | null };
}

let calls: FindCall[];
/** Answers `find_in_results` (may return a promise to answer later). */
let answer: (c: FindCall) => unknown;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  setMacForTests(false);
  scrolledTo.length = 0;
  calls = [];
  answer = () => ({ matches: [], capped: false });
  mockIPC((cmd, args) => {
    if (cmd !== "find_in_results") throw { code: "test.unknown_command", params: {}, detail: cmd };
    const c = args as unknown as FindCall;
    calls.push(c);
    return answer(c);
  });
});

afterEach(() => setMacForTests(null));

/**
 * A grid (with a text field beside it, outside the grid); buttons sort the
 * result (new generation) and load one more page (another part).
 */
function Harness({ find = true }: { find?: boolean }) {
  const [generation, setGeneration] = useState(0);
  const [more, setMore] = useState(false);
  const parts = [{ result_id: "r1", generation }, ...(more ? [{ result_id: "r2", generation: 0 }] : [])];
  return (
    <div>
      <textarea aria-label="elsewhere" />
      <button type="button" onClick={() => setGeneration((g) => g + 1)}>
        sort
      </button>
      <button type="button" onClick={() => setMore(true)}>
        more
      </button>
      <div style={{ height: 400 }}>
        <ResultGrid
          source={source(find ? parts : undefined)}
          kind="MySql"
          tableName="`t`"
          editing={null}
          label="grid"
        />
      </div>
    </div>
  );
}

const findKey = { key: "f", ctrlKey: true };
const bar = () => screen.queryByRole("search", { name: t("grid.find.label") });
const textField = () => screen.getByRole("textbox", { name: t("grid.find.text") });
const counter = () => within(bar()!).getByRole("status");
const cell = (row: number, column: number) => screen.getAllByRole("row")[row + 1]!.querySelectorAll("td")[column]!;

function openAndType(text: string) {
  fireEvent.keyDown(screen.getByRole("table"), findKey);
  fireEvent.change(textField(), { target: { value: text } });
}

const MATCHES: FindMatch[] = [
  { row: 0, col: 1 },
  { row: 2, col: 1 },
  { row: 4, col: 0 },
];

describe("find in grid data", () => {
  it("⌘/Ctrl+F opens the find bar only from the grid, focused on its text", () => {
    renderWithProviders(<Harness />);
    fireEvent.keyDown(screen.getByRole("textbox", { name: "elsewhere" }), findKey);
    expect(bar()).toBeNull();
    fireEvent.keyDown(screen.getByRole("table"), findKey);
    expect(bar()).not.toBeNull();
    expect(textField()).toHaveFocus();
  });

  it("does nothing without a backend result to search", () => {
    renderWithProviders(<Harness find={false} />);
    fireEvent.keyDown(screen.getByRole("table"), findKey);
    expect(bar()).toBeNull();
  });

  it("waits for typing to pause, then searches the result in the order shown", async () => {
    renderWithProviders(<Harness />);
    openAndType("t");
    fireEvent.change(textField(), { target: { value: "tê" } });
    fireEvent.change(textField(), { target: { value: "tên" } });
    expect(calls).toHaveLength(0);
    await waitFor(() => expect(calls).toHaveLength(1), { timeout: FIND_DEBOUNCE_MS * 5 });
    expect(calls[0]).toEqual({
      parts: [{ result_id: "r1", generation: 0 }],
      query: { text: "tên", match_case: false, column: null },
    });

    // Options are part of the search.
    fireEvent.click(screen.getByRole("checkbox", { name: t("grid.find.match_case") }));
    fireEvent.change(screen.getByRole("combobox", { name: t("grid.find.column") }), { target: { value: "1" } });
    await waitFor(() => expect(calls).toHaveLength(2), { timeout: FIND_DEBOUNCE_MS * 5 });
    expect(calls[1]!.query).toEqual({ text: "tên", match_case: true, column: 1 });

    // A sort (new order generation): searched again in the new order.
    fireEvent.click(screen.getByRole("button", { name: "sort" }));
    await waitFor(() => expect(calls).toHaveLength(3), { timeout: FIND_DEBOUNCE_MS * 5 });
    expect(calls[2]!.parts).toEqual([{ result_id: "r1", generation: 1 }]);
  });

  it("drops the answer of an older search", async () => {
    const pending: Record<string, (v: unknown) => void> = {};
    answer = (c) => new Promise((resolve) => (pending[c.query.text] = resolve));
    renderWithProviders(<Harness />);
    openAndType("a");
    await waitFor(() => expect(pending.a).toBeDefined(), { timeout: FIND_DEBOUNCE_MS * 5 });
    fireEvent.change(textField(), { target: { value: "ab" } });
    await waitFor(() => expect(pending.ab).toBeDefined(), { timeout: FIND_DEBOUNCE_MS * 5 });
    await act(async () => pending.ab!({ matches: [MATCHES[0]], capped: false }));
    expect(counter()).toHaveTextContent("1/1");
    await act(async () => pending.a!({ matches: MATCHES, capped: false }));
    expect(counter()).toHaveTextContent("1/1");
  });

  it("Enter / Shift+Enter and the arrows move through the matches, wrapping around; the grid shows each", async () => {
    answer = () => ({ matches: MATCHES, capped: false });
    renderWithProviders(<Harness />);
    openAndType("x");
    await waitFor(() => expect(counter()).toHaveTextContent("1/3"));
    // The first match is scrolled to and selected.
    expect(scrolledTo.at(-1)).toEqual([1, 0]);
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(counter()).toHaveTextContent("2/3");
    expect(scrolledTo.at(-1)).toEqual([1, 2]);
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(counter()).toHaveTextContent("3/3");
    expect(scrolledTo.at(-1)).toEqual([0, 4]);
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(counter()).toHaveTextContent("1/3");
    fireEvent.keyDown(textField(), { key: "Enter", shiftKey: true });
    expect(counter()).toHaveTextContent("3/3");
    fireEvent.click(screen.getByRole("button", { name: t("grid.find.next") }));
    expect(counter()).toHaveTextContent("1/3");
    fireEvent.click(screen.getByRole("button", { name: t("grid.find.previous") }));
    expect(counter()).toHaveTextContent("3/3");
    expect(scrolledTo.at(-1)).toEqual([0, 4]);
  });

  it("says when nothing matches, and when the matches were capped", async () => {
    renderWithProviders(<Harness />);
    openAndType("none");
    await waitFor(() => expect(counter()).toHaveTextContent(t("grid.find.no_results")));
    expect(screen.getByRole("button", { name: t("grid.find.next") })).toBeDisabled();

    answer = () => ({ matches: Array.from({ length: 10_000 }, (_, i) => ({ row: i, col: 0 })), capped: true });
    fireEvent.change(textField(), { target: { value: "many" } });
    await waitFor(() => expect(counter()).toHaveTextContent("1/10,000+"));
  });

  it("highlights the matching cells on screen, the current one stronger; Escape closes and clears them", async () => {
    answer = () => ({ matches: MATCHES, capped: false });
    renderWithProviders(<Harness />);
    openAndType("x");
    await waitFor(() => expect(counter()).toHaveTextContent("1/3"));
    const current = cell(0, 1).dataset.bg;
    const other = cell(2, 1).dataset.bg;
    expect(current).toBeTruthy();
    expect(other).toBeTruthy();
    expect(current).not.toBe(other);
    expect(cell(4, 0).dataset.bg).toBe(other);
    expect(cell(0, 0).dataset.bg).toBeUndefined();
    expect(cell(1, 1).dataset.bg).toBeUndefined();
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(cell(2, 1).dataset.bg).toBe(current);
    expect(cell(0, 1).dataset.bg).toBe(other);

    fireEvent.keyDown(textField(), { key: "Escape" });
    expect(bar()).toBeNull();
    expect(screen.getByRole("table")).toHaveFocus();
    expect(cell(0, 1).dataset.bg).toBeUndefined();
    expect(cell(2, 1).dataset.bg).toBeUndefined();

    // Opened again: the last text, searched again; Escape in the grid closes it too.
    fireEvent.keyDown(screen.getByRole("table"), findKey);
    expect(textField()).toHaveValue("x");
    await waitFor(() => expect(cell(0, 1).dataset.bg).toBe(current));
    fireEvent.keyDown(screen.getByRole("table"), { key: "Escape" });
    expect(bar()).toBeNull();
    expect(cell(0, 1).dataset.bg).toBeUndefined();
  });

  it("searched again for more pages, keeps the current match; after a sort, starts again at the first match", async () => {
    let held: ((v: unknown) => void) | null = null;
    answer = (c) => {
      if (c.parts.some((p) => p.generation > 0)) return new Promise((resolve) => (held = resolve));
      return { matches: c.parts.length > 1 ? [...MATCHES, { row: 4, col: 1 }] : MATCHES, capped: false };
    };
    renderWithProviders(<Harness />);
    openAndType("x");
    await waitFor(() => expect(counter()).toHaveTextContent("1/3"));
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(counter()).toHaveTextContent("2/3");
    const reveals = scrolledTo.length;

    fireEvent.click(screen.getByRole("button", { name: "more" }));
    // Until the new answer, the matches found still name the same rows.
    expect(cell(2, 1).dataset.bg).toBeTruthy();
    await waitFor(() => expect(counter()).toHaveTextContent("2/4"));
    expect(scrolledTo).toHaveLength(reveals);

    fireEvent.click(screen.getByRole("button", { name: "sort" }));
    // Rows moved: no highlight until the search in the new order answers.
    expect(cell(2, 1).dataset.bg).toBeUndefined();
    expect(counter()).toBeEmptyDOMElement();
    await waitFor(() => expect(held).not.toBeNull());
    // A match sits where the current one was (row 2, column 1), but that is
    // another row now: the current match is the first in the new order, shown.
    await act(async () =>
      held!({
        matches: [
          { row: 1, col: 0 },
          { row: 2, col: 1 },
        ],
        capped: false,
      }),
    );
    expect(counter()).toHaveTextContent("1/2");
    expect(scrolledTo.at(-1)).toEqual([0, 1]);
    expect(cell(1, 0).dataset.bg).not.toBe(cell(2, 1).dataset.bg);
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(counter()).toHaveTextContent("2/2");
    expect(scrolledTo.at(-1)).toEqual([1, 2]);
  });

  it("never shows or moves through an older text's matches while a newer search runs", async () => {
    const pending: Record<string, (v: unknown) => void> = {};
    answer = (c) => (c.query.text === "x" ? { matches: MATCHES, capped: false } : new Promise((r) => (pending[c.query.text] = r)));
    renderWithProviders(<Harness />);
    openAndType("x");
    await waitFor(() => expect(counter()).toHaveTextContent("1/3"));
    const reveals = scrolledTo.length;
    fireEvent.change(textField(), { target: { value: "xy" } });
    expect(counter()).toBeEmptyDOMElement();
    expect(cell(0, 1).dataset.bg).toBeUndefined();
    fireEvent.keyDown(textField(), { key: "Enter" });
    expect(screen.getByRole("button", { name: t("grid.find.next") })).toBeDisabled();
    expect(scrolledTo).toHaveLength(reveals);
    await waitFor(() => expect(pending.xy).toBeDefined());
    await act(async () => pending.xy!({ matches: [{ row: 3, col: 1 }], capped: false }));
    expect(counter()).toHaveTextContent("1/1");
    expect(scrolledTo.at(-1)).toEqual([1, 3]);
  });

  it("a failed search clears the matches shown before, next to its error", async () => {
    answer = (c) => {
      if (c.parts.length > 1) throw { code: "run.result_not_found", params: {}, detail: null };
      return { matches: MATCHES, capped: false };
    };
    renderWithProviders(<Harness />);
    openAndType("x");
    await waitFor(() => expect(counter()).toHaveTextContent("1/3"));
    // More pages: the same rows plus some, searched again, and that fails.
    fireEvent.click(screen.getByRole("button", { name: "more" }));
    expect(await within(bar()!).findByRole("alert")).toBeInTheDocument();
    expect(counter()).toBeEmptyDOMElement();
    expect(cell(0, 1).dataset.bg).toBeUndefined();
  });

  it("shows a search error, but not a reordered result (its new order is searched next)", async () => {
    answer = () => {
      throw { code: "run.result_reordered", params: {}, detail: null };
    };
    renderWithProviders(<Harness />);
    openAndType("x");
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(within(bar()!).queryByRole("alert")).toBeNull();
    answer = () => {
      throw { code: "run.result_not_found", params: {}, detail: null };
    };
    fireEvent.change(textField(), { target: { value: "y" } });
    expect(await within(bar()!).findByRole("alert")).toBeInTheDocument();
  });
});
