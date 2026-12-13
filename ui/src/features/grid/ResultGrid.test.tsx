import { mockIPC } from "@tauri-apps/api/mocks";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { ColumnMeta_Serialize, IpcValue } from "@/ipc/bindings";
import { EMPTY_EDITS } from "@/features/table-data/editState";
import { renderWithProviders } from "@/test/render";
import { type GridEditing, type GridSource, ResultGrid } from "./ResultGrid";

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

function source(
  partial = false,
  copyParts?: GridSource["copyParts"],
  insertTable?: GridSource["insertTable"],
): GridSource {
  return {
    key: "r1",
    columns: [col("id"), col("tên")],
    rowCount: ROWS.length,
    row: (i) => ROWS[i],
    requestRows: () => undefined,
    fetchFull: () => Promise.reject(new Error("unused")),
    partial,
    copyParts,
    insertTable,
  };
}

let writeText: ReturnType<typeof vi.fn<(text: string) => Promise<void>>>;

/** After `userEvent.setup()`, which installs its own clipboard. */
function mockClipboard() {
  writeText = vi.fn<(text: string) => Promise<void>>(() => Promise.resolve());
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  mockClipboard();
});

function renderGrid(editing: GridEditing | null = null, partial = false) {
  renderWithProviders(<ResultGrid source={source(partial)} kind="MySql" tableName="`users`" editing={editing} label="grid" />);
  return screen.getByRole("region", { name: "grid" });
}

const marker = (n: number) => screen.getByRole("rowheader", { name: String(n) });
const selectedRowNumbers = () =>
  screen
    .getAllByRole("row")
    .filter((r) => r.getAttribute("aria-selected") === "true")
    .map((r) => within(r).getByRole("rowheader").textContent);
const status = () => screen.queryByRole("status");

describe("selecting whole rows in the margin", () => {
  it("a click selects the row; ⌘/Ctrl+click toggles; Shift+click selects the range", () => {
    renderGrid();
    fireEvent.click(marker(2));
    expect(selectedRowNumbers()).toEqual(["2"]);
    expect(status()).toHaveTextContent(t("grid.rows_selected", { count: 1 }));
    fireEvent.click(marker(4), { ctrlKey: true });
    expect(selectedRowNumbers()).toEqual(["2", "4"]);
    fireEvent.click(marker(2), { ctrlKey: true });
    expect(selectedRowNumbers()).toEqual(["4"]);
    fireEvent.click(marker(1), { shiftKey: true });
    expect(selectedRowNumbers()).toEqual(["1", "2", "3", "4"]);
    expect(status()).toHaveTextContent(t("grid.rows_selected", { count: 4 }));
  });

  it("dragging down the margin selects the rows passed over", () => {
    renderGrid();
    fireEvent.pointerDown(marker(2));
    fireEvent.click(marker(2));
    fireEvent.mouseMove(marker(3), { buttons: 1 });
    fireEvent.mouseMove(marker(5), { buttons: 1 });
    expect(selectedRowNumbers()).toEqual(["2", "3", "4", "5"]);
    fireEvent.pointerUp(window);
    fireEvent.mouseMove(marker(1), { buttons: 0 });
    expect(selectedRowNumbers()).toEqual(["2", "3", "4", "5"]);
  });

  it("the corner and ⌘/Ctrl+A select every loaded row; Escape clears", () => {
    const grid = renderGrid(null, true);
    fireEvent.click(screen.getByRole("columnheader", { name: "select all rows" }));
    expect(selectedRowNumbers()).toHaveLength(5);
    // More rows on the server: only the loaded ones are selected, and the status says so.
    expect(status()).toHaveTextContent(`${t("grid.rows_selected", { count: 5 })} · ${t("grid.loaded_rows_only")}`);
    fireEvent.keyDown(screen.getByRole("table"), { key: "Escape" });
    expect(selectedRowNumbers()).toEqual([]);
    expect(status()).toBeNull();
    fireEvent.keyDown(grid, { key: "a", ctrlKey: true });
    expect(selectedRowNumbers()).toHaveLength(5);
  });

  it("⌘/Ctrl+C copies the selected rows; a cell range keeps the grid's own copy", () => {
    const grid = renderGrid();
    fireEvent.click(marker(1));
    fireEvent.click(marker(3), { ctrlKey: true });
    const copyKey = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
    grid.dispatchEvent(copyKey);
    expect(copyKey.defaultPrevented).toBe(true);
    expect(writeText).toHaveBeenCalledWith("1\ttên 1\n3\ttên 3");

    writeText.mockClear();
    fireEvent.click(within(grid).getByRole("cell", { name: "tên 2" }));
    const cellCopy = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
    grid.dispatchEvent(cellCopy);
    expect(cellCopy.defaultPrevented).toBe(false);
    expect(writeText).not.toHaveBeenCalled();
  });

  it("the context menu of a selected row acts on the selection; Delete only when editable", async () => {
    const user = userEvent.setup();
    mockClipboard();
    renderGrid();
    fireEvent.click(marker(2));
    fireEvent.click(marker(3), { ctrlKey: true });
    fireEvent.contextMenu(screen.getByRole("cell", { name: "tên 3" }));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_rows_header") }));
    expect(writeText).toHaveBeenLastCalledWith("id\ttên\n2\ttên 2\n3\ttên 3");
    fireEvent.contextMenu(marker(2));
    expect(await screen.findByRole("menuitem", { name: t("grid.copy_rows_tsv", { count: 2 }) })).toBeInTheDocument();
    await user.click(screen.getByRole("menuitem", { name: t("grid.copy_rows_insert", { count: 2 }) }));
    expect(writeText.mock.lastCall![0]).toContain("INSERT INTO `users`");
    fireEvent.contextMenu(marker(2));
    await screen.findByRole("menuitem", { name: t("grid.copy_rows_tsv", { count: 2 }) });
    expect(screen.queryByRole("menuitem", { name: t("grid.delete_rows", { count: 2 }) })).toBeNull();
  });

  it("deleting marks only the selected rows, and only in an editable grid", async () => {
    const user = userEvent.setup();
    const dispatch = vi.fn();
    const grid = renderGrid({ state: EMPTY_EDITS, dispatch });
    fireEvent.click(marker(2));
    fireEvent.click(marker(4), { ctrlKey: true });
    fireEvent.keyDown(grid, { key: "Delete", ctrlKey: true });
    expect(dispatch.mock.calls.map(([a]) => a)).toEqual([
      { type: "deleteRow", row: { kind: "existing", index: 1 } },
      { type: "deleteRow", row: { kind: "existing", index: 3 } },
    ]);
    dispatch.mockClear();
    fireEvent.contextMenu(marker(4));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_rows", { count: 2 }) }));
    expect(dispatch).toHaveBeenCalledTimes(2);
  });

  it("a read-only grid ignores the delete shortcut", () => {
    const grid = renderGrid(null);
    fireEvent.click(marker(2));
    // Nothing to dispatch to: no error, the selection stays.
    fireEvent.keyDown(grid, { key: "Delete", ctrlKey: true });
    expect(selectedRowNumbers()).toEqual(["2"]);
  });
});

describe("copying full values through the backend", () => {
  let calls: { parts: unknown; columns: unknown; format: unknown; header: unknown; target: unknown }[];
  let failWith: unknown;

  beforeEach(() => {
    calls = [];
    failWith = null;
    mockIPC((cmd, args) => {
      if (cmd === "list_connections") return [];
      if (cmd !== "copy_rows") throw { code: "test.unknown_command", params: {}, detail: cmd };
      const a = args as Record<string, unknown>;
      if (failWith) throw failWith;
      calls.push({ parts: a.parts, columns: a.columns, format: a.format, header: a.header, target: a.target });
      return `formatted ${String(a.format)}`;
    });
  });

  function renderCopyGrid(insertTable?: GridSource["insertTable"], editing: GridEditing | null = null) {
    const parts = (rows: number[]) => [{ result_id: "r1", rows, generation: 0 }];
    renderWithProviders(
      <ResultGrid source={source(false, parts, insertTable)} kind="Postgres" tableName="`users`" editing={editing} label="grid" />,
    );
    return screen.getByRole("region", { name: "grid" });
  }

  it("the selected rows' menu copies them as CSV or JSON; Ctrl+C as TSV, all from copy_rows", async () => {
    const user = userEvent.setup();
    mockClipboard();
    const grid = renderCopyGrid();
    fireEvent.click(marker(2));
    fireEvent.click(marker(5), { ctrlKey: true });
    fireEvent.contextMenu(marker(5));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_rows_csv", { count: 2 }) }));
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("formatted Csv"));
    expect(calls.at(-1)).toEqual({ parts: [{ result_id: "r1", rows: [1, 4], generation: 0 }], columns: null, format: "Csv", header: false, target: null });

    fireEvent.contextMenu(marker(2));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_rows_json", { count: 2 }) }));
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("formatted Json"));

    fireEvent.contextMenu(marker(2));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_rows_header") }));
    await waitFor(() => expect(calls.at(-1)).toMatchObject({ format: "Tsv", header: true }));

    fireEvent.keyDown(grid, { key: "c", ctrlKey: true });
    await waitFor(() =>
      expect(calls.at(-1)).toEqual({ parts: [{ result_id: "r1", rows: [1, 4], generation: 0 }], columns: null, format: "Tsv", header: false, target: null }),
    );
    expect(writeText).toHaveBeenLastCalledWith("formatted Tsv");
  });

  it("a cell's menu copies that cell (or its selected range) as CSV or JSON", async () => {
    const user = userEvent.setup();
    mockClipboard();
    renderCopyGrid();
    fireEvent.contextMenu(screen.getByRole("cell", { name: "tên 3" }));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_range_csv") }));
    await waitFor(() =>
      expect(calls.at(-1)).toEqual({ parts: [{ result_id: "r1", rows: [2], generation: 0 }], columns: [1], format: "Csv", header: false, target: null }),
    );
    expect(writeText).toHaveBeenLastCalledWith("formatted Csv");
  });

  it("says why when the copy fails (e.g. too large)", async () => {
    const user = userEvent.setup();
    mockClipboard();
    failWith = { code: "copy.too_large", params: { mb: 50 }, detail: null };
    renderCopyGrid();
    fireEvent.click(marker(1));
    fireEvent.contextMenu(marker(1));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_rows_json", { count: 1 }) }));
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.copy.too_large", { mb: 50 }));
    expect(writeText).not.toHaveBeenCalled();
  });

  it("Ctrl+C on a cell range (or one cell) copies its full values through copy_rows", async () => {
    const grid = renderCopyGrid();
    fireEvent.click(within(grid).getByRole("cell", { name: "1" }));
    fireEvent.click(within(grid).getByRole("cell", { name: "tên 3" }), { shiftKey: true });
    const copyKey = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
    grid.dispatchEvent(copyKey);
    // The grid's own (preview) copy does not run.
    expect(copyKey.defaultPrevented).toBe(true);
    await waitFor(() =>
      expect(calls.at(-1)).toEqual({ parts: [{ result_id: "r1", rows: [0, 1, 2], generation: 0 }], columns: [0, 1], format: "Tsv", header: false, target: null }),
    );
    expect(writeText).toHaveBeenLastCalledWith("formatted Tsv");

    // One cell: the same path, that cell only.
    fireEvent.click(within(grid).getByRole("cell", { name: "tên 5" }));
    fireEvent.keyDown(grid, { key: "c", ctrlKey: true });
    await waitFor(() => expect(calls.at(-1)).toMatchObject({ parts: [{ result_id: "r1", rows: [4], generation: 0 }], columns: [1] }));
  });

  it("a range over a pending change keeps the grid's own copy", () => {
    const updates = new Map([[1, { key: [], cells: new Map([[1, { t: "text" as const, v: "edited" }]]) }]]);
    const grid = renderCopyGrid(undefined, { state: { ...EMPTY_EDITS, updates } as never, dispatch: vi.fn() });
    fireEvent.click(within(grid).getByRole("cell", { name: "1" }));
    fireEvent.click(within(grid).getByRole("cell", { name: "tên 3" }), { shiftKey: true });
    const copyKey = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
    grid.dispatchEvent(copyKey);
    expect(copyKey.defaultPrevented).toBe(false);
    expect(calls).toEqual([]);
  });

  it("Ctrl+C on whole rows with pending changes or added rows keeps the grid's own copy, like a range", async () => {
    const user = userEvent.setup();
    mockClipboard();
    const updates = new Map([[1, { key: [], cells: new Map([[1, { t: "text" as const, v: "edited" }]]) }]]);
    const inserts = [new Map([[1, { t: "text" as const, v: "added" }]])];
    const grid = renderCopyGrid(undefined, { state: { ...EMPTY_EDITS, updates, inserts } as never, dispatch: vi.fn() });
    const ctrlC = () => {
      const e = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
      grid.dispatchEvent(e);
      return e.defaultPrevented;
    };

    // Row 2 has a pending change: the grid copies what it shows ("edited").
    fireEvent.click(marker(2));
    expect(ctrlC()).toBe(false);
    // Every row, the added one (6) included: the grid's copy too (nothing dropped).
    fireEvent.keyDown(grid, { key: "a", ctrlKey: true });
    expect(selectedRowNumbers()).toHaveLength(6);
    expect(ctrlC()).toBe(false);
    expect(calls).toEqual([]);

    // The selected rows' menu copies the values shown.
    fireEvent.click(marker(2));
    fireEvent.click(marker(6), { ctrlKey: true });
    fireEvent.contextMenu(marker(2));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_rows_tsv", { count: 2 }) }));
    expect(writeText).toHaveBeenLastCalledWith("2\tedited\n\tadded");
    expect(calls).toEqual([]);

    // Rows without changes: full values from copy_rows as before.
    fireEvent.click(marker(1));
    expect(ctrlC()).toBe(true);
    await waitFor(() => expect(calls.at(-1)).toMatchObject({ parts: [{ result_id: "r1", rows: [0], generation: 0 }], columns: null, format: "Tsv" }));
  });

  it("Copy as INSERT goes through copy_rows with the table and dialect; an unknown table says so", async () => {
    const table = { database: "shop", schema: "public", name: "users" };
    const grid = renderCopyGrid(table);
    fireEvent.click(marker(1));
    fireEvent.click(marker(2), { ctrlKey: true });
    fireEvent.keyDown(grid, { key: "C", ctrlKey: true, shiftKey: true });
    await waitFor(() =>
      expect(calls.at(-1)).toEqual({
        parts: [{ result_id: "r1", rows: [0, 1], generation: 0 }],
        columns: null,
        format: "Insert",
        header: false,
        target: { kind: "Postgres", table },
      }),
    );
    expect(writeText).toHaveBeenLastCalledWith("formatted Insert");
    expect(screen.queryByRole("note")).toBeNull();
  });

  it("Copy as INSERT without a known table uses the placeholder and notes it", async () => {
    const user = userEvent.setup();
    mockClipboard();
    renderCopyGrid(null);
    fireEvent.contextMenu(screen.getByRole("cell", { name: "tên 2" }));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_row_insert") }));
    await waitFor(() => expect(calls.at(-1)).toMatchObject({ format: "Insert", parts: [{ result_id: "r1", rows: [1], generation: 0 }], target: { kind: "Postgres", table: null } }));
    expect(await screen.findByRole("note")).toHaveTextContent(t("grid.insert_placeholder"));
  });
});
