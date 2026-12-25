import { EditorView } from "@codemirror/view";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { type Tab, useTabs } from "@/app/tabsStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { i18n } from "@/i18n";
import type { ConfirmItem_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { MongoCollectionTab } from "./MongoCollectionTab";
import { defaultTabState } from "./mongoTabState";
import { type MockOptions, OID1, OID2, ipcError, mockMongo, mongoConnection, t, target } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

/** DOC1 as the editor gets it from `mongo_document_text`. */
const DOC1_TEXT = ["{", '  _id: ObjectId("65a1b2c3d4e5f60718293a01"),', '  name: "Ana",', "  qty: 5", "}"].join("\n");

function setup(opts: MockOptions) {
  const calls = mockMongo(opts);
  const tab: Tab = { id: "t1", kind: "mongo_collection", title: "orders", connId: "m1", database: "shop", target, mongoState: defaultTabState(target) };
  useTabs.setState({ tabs: [tab], activeId: "t1" });
  renderWithProviders(
    <>
      <MongoCollectionTab tab={tab} />
      <GatedCallHost />
    </>,
  );
  return calls;
}

/** The first page is shown and the connection known (the write buttons are there). */
async function ready(calls: { finds: unknown[] }) {
  await waitFor(() => expect(calls.finds).toHaveLength(1));
  await screen.findByRole("button", { name: t("mongo.doc.insert") });
}

const needsConfirmation = (items: ConfirmItem_Serialize[]) => ({ kind: "needs_confirmation", token: "tok", items });
const updated = { kind: "done", value: { result: { t: "updated", v: { matched: 1, modified: 1 } }, warnings: [] } };
const marker = (n: number) => screen.getByRole("rowheader", { name: String(n) });
const editor = () => EditorView.findFromDOM(screen.getByRole("textbox", { name: t("mongo.doc.editor") }))!;

async function openEditor() {
  const user = userEvent.setup();
  fireEvent.click(marker(1));
  await user.click(screen.getByRole("button", { name: t("mongo.doc.edit") }));
  return user;
}

describe("DocumentDialog", () => {
  it("DocumentDialog_edit_previews_and_confirms", async () => {
    const calls = setup({
      connection: mongoConnection("Prod"),
      documentText: () => DOC1_TEXT,
      write: (n) =>
        n === 0
          ? needsConfirmation([{ statement_index: 0, sql_preview: "db.orders.replaceOne(…)", reason: { kind: "prod_write" }, type_name: null, ddl: null }])
          : updated,
    });
    await ready(calls);
    const user = await openEditor();
    const dialog = await screen.findByRole("dialog");
    // The editor holds the stored document, from `mongo_document_text` (even though the row came inline).
    await waitFor(() => expect(editor().state.doc.toString()).toBe(DOC1_TEXT));
    expect(calls.texts).toEqual([{ resultId: "r1", index: 0 }]);

    const edited = DOC1_TEXT.replace('"Ana"', '"Eva"');
    act(() => editor().dispatch({ changes: { from: 0, to: editor().state.doc.length, insert: edited } }));
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    expect(calls.checks).toEqual([{ text: edited, what: "document" }]);
    const preview = await within(dialog).findByLabelText(t("mongo.write.preview"));
    expect(preview.textContent).toBe(`db.orders.replaceOne({_id: ObjectId("65a1b2c3d4e5f60718293a01")}, ${edited})`);
    expect(calls.writes).toHaveLength(0);

    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.save") }));
    // Prod: the safety gate asks too.
    const gate = await screen.findByRole("alertdialog");
    expect(gate).toHaveTextContent("db.orders.replaceOne(…)");
    // The stored document the edit started from goes along: a document changed meanwhile is not replaced.
    expect(calls.writes).toEqual([{ op: { t: "replace_by_id", v: { id: OID1, document: edited, expected: DOC1_TEXT } }, confirmToken: null }]);
    await user.click(within(gate).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(calls.writes).toHaveLength(2));
    expect(calls.writes[1]).toEqual({ op: { t: "replace_by_id", v: { id: OID1, document: edited, expected: DOC1_TEXT } }, confirmToken: "tok" });
    // Saved: the dialog closes and the page is read again (the old result released).
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
  });

  it("a document whose text cannot round-trip opens no editor: it explains that fields can still be edited", async () => {
    const calls = setup({ documentText: () => Promise.reject(ipcError("mongo.json_invalid", { line: "1", column: "1" })) });
    await ready(calls);
    await openEditor();
    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t("mongo.doc.not_editable_as_text"));
    expect(within(dialog).queryByRole("textbox", { name: t("mongo.doc.editor") })).toBeNull();
    expect(within(dialog).queryByRole("button", { name: t("mongo.write.review") })).toBeNull();
    expect(calls.writes).toHaveLength(0);
  });

  it("the driver's mongo.document_not_editable gives the same explanation and reloads, never retrying", async () => {
    const calls = setup({ documentText: () => DOC1_TEXT, write: () => Promise.reject(ipcError("mongo.document_not_editable")) });
    await ready(calls);
    const user = await openEditor();
    const dialog = await screen.findByRole("dialog");
    await waitFor(() => expect(editor().state.doc.toString()).toBe(DOC1_TEXT));
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    await user.click(await within(dialog).findByRole("button", { name: t("mongo.write.save") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText(t("mongo.doc.not_editable_as_text"))).toBeInTheDocument();
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.writes).toHaveLength(1);
  });

  it.each(["duplicate_keys", "not_round_trippable"])(
    "a document whose text cannot write it back (%s) is explained for what it is, not as changed",
    async (reason) => {
      const calls = setup({ documentText: () => DOC1_TEXT, write: () => Promise.reject(ipcError("mongo.document_not_editable", { reason })) });
      await ready(calls);
      const user = await openEditor();
      const dialog = await screen.findByRole("dialog");
      await waitFor(() => expect(editor().state.doc.toString()).toBe(DOC1_TEXT));
      await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
      await user.click(await within(dialog).findByRole("button", { name: t("mongo.write.save") }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(await screen.findByText(t(`errors.mongo.document_not_editable_${reason}`))).toBeInTheDocument();
      expect(screen.queryByText(t("mongo.doc.not_editable_as_text"))).toBeNull();
      await waitFor(() => expect(calls.finds).toHaveLength(2));
      expect(calls.writes).toHaveLength(1);
    },
  );

  it.each(["mongo.id_changed", "edit.affected_rows_mismatch"])("%s is shown and the page reloads, with no retry", async (code) => {
    const params: Record<string, string> = code === "edit.affected_rows_mismatch" ? { statement: "1", expected: "1", actual: "0" } : {};
    const calls = setup({ documentText: () => DOC1_TEXT, write: () => Promise.reject(ipcError(code, params)) });
    await ready(calls);
    const user = await openEditor();
    const dialog = await screen.findByRole("dialog");
    await waitFor(() => expect(editor().state.doc.toString()).toBe(DOC1_TEXT));
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    await user.click(await within(dialog).findByRole("button", { name: t("mongo.write.save") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const notice = await screen.findByRole("alert");
    expect(notice).toHaveTextContent(t(`errors.${code}`, params));
    expect(notice).toHaveTextContent(t("mongo.write.reloaded"));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.writes).toHaveLength(1);
  });

  it("Insert takes one document or an array, previews insertMany and inserts", async () => {
    const calls = setup({ write: () => ({ kind: "done", value: { result: { t: "inserted", v: { count: 1 } }, warnings: [] } }) });
    await ready(calls);
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: t("mongo.doc.insert") }));
    const dialog = await screen.findByRole("dialog");
    act(() => editor().dispatch({ changes: { from: 0, to: editor().state.doc.length, insert: "{a: 1}" } }));
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    expect(calls.checks).toEqual([{ text: "{a: 1}", what: "documents" }]);
    expect((await within(dialog).findByLabelText(t("mongo.write.preview"))).textContent).toBe("db.orders.insertMany([{a: 1}])");
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.save") }));
    await waitFor(() => expect(calls.writes).toEqual([{ op: { t: "insert", v: { documents: "{a: 1}" } }, confirmToken: null }]));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
  });

  it("delete_documents_shows_only_gate_dialog", async () => {
    const sqlPreview = `db.orders.deleteMany({_id: {$in: [${OID1}, ${OID2}]}})`;
    const calls = setup({
      write: (n) =>
        n === 0
          ? needsConfirmation([
              {
                statement_index: 0,
                sql_preview: sqlPreview,
                reason: { kind: "dangerous", reason: { t: "delete_documents", v: { collection: "orders", count: 2 } } },
                type_name: null,
                ddl: null,
              },
            ])
          : { kind: "done", value: { result: { t: "deleted", v: { count: 2 } }, warnings: [] } },
    });
    await ready(calls);
    const user = userEvent.setup();
    fireEvent.click(marker(1));
    fireEvent.click(marker(2), { ctrlKey: true });
    await user.click(screen.getByRole("button", { name: t("mongo.doc.delete") }));
    // One dialog: the gate's, whose text is the operation's own preview.
    const gate = await screen.findByRole("alertdialog");
    expect(screen.getAllByRole("alertdialog")).toHaveLength(1);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(within(gate).getByText(sqlPreview)).toBeInTheDocument();
    expect(calls.writes).toEqual([{ op: { t: "delete_by_ids", v: { ids: [OID1, OID2] } }, confirmToken: null }]);
    await user.click(within(gate).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(calls.writes).toHaveLength(2));
    expect(calls.writes[1]).toEqual({ op: { t: "delete_by_ids", v: { ids: [OID1, OID2] } }, confirmToken: "tok" });
    await waitFor(() => expect(calls.finds).toHaveLength(2));
  });
});
