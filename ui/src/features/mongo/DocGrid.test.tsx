import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { DocWrite_Deserialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { DocGrid } from "./DocGrid";
import type { WriteResult } from "./DocumentDialog";
import { COLUMNS, DOC1, DOC3_TEXT, OID1, OID3, mockMongo, page, t, target } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

function renderGrid(editable = true) {
  const onWrite = vi.fn<(op: DocWrite_Deserialize) => Promise<WriteResult>>(() => Promise.resolve({ kind: "done" }));
  const onSelectedChange = vi.fn();
  renderWithProviders(
    <DocGrid
      page={page()}
      resultId="r1"
      rowOffset={0}
      target={target}
      editable={editable}
      selected={[]}
      onSelectedChange={onSelectedChange}
      onWrite={onWrite}
      label="documents"
    />,
  );
  return { onWrite, onSelectedChange };
}

const headers = () => screen.getAllByRole("columnheader").map((h) => h.textContent).filter((h) => h !== "");
const cell = (row: number, col: string) => {
  const tr = screen.getAllByRole("row")[row + 1]!;
  // The first cell of a row is its number (row marker).
  return within(tr).getAllByRole("cell")[COLUMNS.indexOf(col)]!;
};

/** Double-clicks a cell, types `text` as its new value, reviews and saves. */
async function editCell(row: number, col: string, text: string) {
  const user = userEvent.setup();
  fireEvent.doubleClick(cell(row, col));
  const dialog = await screen.findByRole("dialog");
  const field = within(dialog).getByRole("textbox", { name: t("mongo.grid.value") });
  await user.clear(field);
  await user.type(field, text);
  await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
  const preview = await within(dialog).findByLabelText(t("mongo.write.preview"));
  await user.click(within(dialog).getByRole("button", { name: t("mongo.write.save") }));
  return preview.textContent;
}

describe("DocGrid", () => {
  it("DocGrid_flattens_columns_id_first_missing_vs_null", () => {
    mockMongo();
    renderGrid();
    expect(headers()).toEqual(COLUMNS);
    expect(cell(0, "_id")).toHaveTextContent("65a1b2c3d4e5f60718293a01");
    expect(cell(0, "name")).toHaveTextContent("Ana");
    // Nested values are summarised: a document as {…}, an array by its length.
    expect(cell(0, "tags")).toHaveTextContent("[2]");
    expect(cell(0, "meta")).toHaveTextContent("{…}");
    // null is shown as such; a missing field is blank (and told apart from an empty string).
    expect(cell(1, "name")).toHaveTextContent("null");
    expect(cell(1, "qty").textContent).toBe("");
    expect(cell(1, "big")).toHaveTextContent("9007199254740993");
  });

  it("a scalar cell edit sends SetFields with only that field, in shell syntax of its type", async () => {
    mockMongo();
    const { onWrite } = renderGrid();
    const preview = await editCell(0, "name", "Bob");
    await waitFor(() => expect(onWrite).toHaveBeenCalledTimes(1));
    expect(onWrite.mock.calls[0]![0]).toEqual({ t: "set_fields", v: { id: OID1, set: [["name", '"Bob"']], unset: [] } });
    expect(preview).toBe('db.orders.updateOne({_id: ObjectId("65a1b2c3d4e5f60718293a01")}, {$set: {"name": "Bob"}})');
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("an Int32 cell stays Int32: text that is not one is refused before anything is sent", async () => {
    mockMongo();
    const { onWrite } = renderGrid();
    const user = userEvent.setup();
    fireEvent.doubleClick(cell(0, "qty"));
    const dialog = await screen.findByRole("dialog");
    const field = within(dialog).getByRole("textbox", { name: t("mongo.grid.value") });
    expect(field).toHaveValue("5");
    await user.clear(field);
    await user.type(field, "5.5");
    expect(within(dialog).getByRole("alert")).toHaveTextContent(t("mongo.grid.invalid.int32"));
    expect(within(dialog).getByRole("button", { name: t("mongo.write.review") })).toBeDisabled();
    expect(onWrite).not.toHaveBeenCalled();
  });

  it("DocGrid_edit_dotted_or_dollar_key_uses_replace_by_id", async () => {
    const calls = mockMongo();
    const { onWrite } = renderGrid();

    // Inline document: the whole document from `ejson`, that key replaced, nothing else changed.
    await editCell(0, "a.b", "7");
    await waitFor(() => expect(onWrite).toHaveBeenCalledTimes(1));
    const first = onWrite.mock.calls[0]![0];
    expect(first.t).toBe("replace_by_id");
    if (first.t !== "replace_by_id") throw new Error("unreachable");
    expect(first.v.id).toBe(OID1);
    // Replaced only if the stored document is still the one the edit started from.
    expect(first.v.expected).toBe(DOC1);
    expect(first.v.document).toBe(
      [
        "{",
        '  _id: ObjectId("65a1b2c3d4e5f60718293a01"),',
        '  name: "Ana",',
        "  qty: 5,",
        "  tags: [",
        '    "a",',
        '    "b"',
        "  ],",
        "  meta: {",
        "    x: null",
        "  },",
        '  "a.b": 7,',
        '  $k: "v"',
        "}",
      ].join("\n"),
    );
    expect(calls.texts).toEqual([]);

    // A key starting with `$`.
    await editCell(0, "$k", "w");
    await waitFor(() => expect(onWrite).toHaveBeenCalledTimes(2));
    const second = onWrite.mock.calls[1]![0];
    expect(second.t === "replace_by_id" && second.v.document.includes('  $k: "w"\n}')).toBe(true);

    // A document too large to come inline: its stored text is loaded first, never rebuilt from the row.
    await editCell(2, "a.b", "y");
    await waitFor(() => expect(onWrite).toHaveBeenCalledTimes(3));
    expect(calls.texts).toEqual([{ resultId: "r1", index: 2 }]);
    expect(onWrite.mock.calls[2]![0]).toEqual({
      t: "replace_by_id",
      v: { id: OID3, document: DOC3_TEXT.replace('"a.b": "x"', '"a.b": "y"'), expected: DOC3_TEXT },
    });
    // Never a dotted SetFields path.
    expect(onWrite.mock.calls.every(([op]) => op.t === "replace_by_id")).toBe(true);
  });

  it("a document whose text cannot round-trip is not replaced: the dialog explains and sends nothing", async () => {
    const calls = mockMongo({
      documentText: () => {
        throw { code: "mongo.json_invalid", params: { line: "1", column: "1" }, detail: null };
      },
    });
    const { onWrite } = renderGrid();
    const user = userEvent.setup();
    fireEvent.doubleClick(cell(2, "a.b"));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByRole("textbox", { name: t("mongo.grid.value") }), "y");
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t("mongo.doc.not_editable_as_text"));
    expect(calls.texts).toHaveLength(1);
    expect(within(dialog).queryByRole("button", { name: t("mongo.write.save") })).toBeNull();
    expect(onWrite).not.toHaveBeenCalled();
  });

  it("offers no edit when the result is read-only, nor on _id, nested or missing cells", async () => {
    mockMongo();
    renderGrid(false);
    fireEvent.doubleClick(cell(0, "name"));
    await Promise.resolve();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("does not edit _id, nested, missing or ambiguous cells of an editable result", async () => {
    mockMongo();
    renderGrid(true);
    for (const [row, col] of [
      [0, "_id"],
      [0, "tags"],
      [0, "meta"],
      [1, "qty"],
      [1, "name"],
    ] as const) {
      fireEvent.doubleClick(cell(row, col));
      await Promise.resolve();
      expect(screen.queryByRole("dialog"), `${row}:${col}`).toBeNull();
    }
  });
});
