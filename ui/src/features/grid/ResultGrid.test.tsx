import { fireEvent, screen, within } from "@testing-library/react";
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

function source(partial = false): GridSource {
  return {
    key: "r1",
    columns: [col("id"), col("tên")],
    rowCount: ROWS.length,
    row: (i) => ROWS[i],
    requestRows: () => undefined,
    fetchFull: () => Promise.reject(new Error("unused")),
    partial,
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
