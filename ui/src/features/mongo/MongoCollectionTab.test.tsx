import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { StrictMode } from "react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { type Tab, useTabs } from "@/app/tabsStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { MongoCollectionTab } from "./MongoCollectionTab";
import { defaultTabState, type MongoTabState } from "./mongoTabState";
import { COLUMNS, DOC1, type MockOptions, OID1, mockMongo, page, resultView, rows, t, target } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

function setup(opts: MockOptions = {}, state: Partial<MongoTabState> = {}) {
  const calls = mockMongo(opts);
  const tab: Tab = {
    id: "t1",
    kind: "mongo_collection",
    title: "orders",
    connId: "m1",
    database: "shop",
    target,
    mongoState: { ...defaultTabState(target), ...state },
  };
  useTabs.setState({ tabs: [tab], activeId: "t1" });
  const rendered = renderWithProviders(
    <>
      <MongoCollectionTab tab={tab} />
      <GatedCallHost />
    </>,
  );
  return { calls, ...rendered };
}

const button = (name: string) => screen.getByRole("button", { name });
const nameCell = (row: number) => within(screen.getAllByRole("row")[row + 1]!).getAllByRole("cell")[COLUMNS.indexOf("name")]!;

describe("MongoCollectionTab", () => {
  it("MongoCollectionTab_releases_previous_page_result", async () => {
    // The byte cap cut the first page short: 3 documents, more on the server.
    const { calls, unmount } = setup({ find: (n) => resultView(`r${n + 1}`, { page: page({ has_more: n === 0 }) }) });
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    expect(await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }))).toBeInTheDocument();

    await user.click(button(t("mongo.result.next")));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    // The next page starts after the documents actually shown, not 500 further.
    expect(calls.finds[1]!.req).toMatchObject({ skip: 3, limit: null });
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
    expect(await screen.findByText(t("mongo.result.range", { from: 4, to: 6 }))).toBeInTheDocument();

    await user.click(button(t("mongo.result.previous")));
    await waitFor(() => expect(calls.finds).toHaveLength(3));
    expect(calls.finds[2]!.req).toMatchObject({ skip: 0 });
    await waitFor(() => expect(calls.released).toEqual(["r1", "r2"]));

    // Running again releases the page it replaces.
    await user.click(button(t("mongo.query.run")));
    await waitFor(() => expect(calls.released).toEqual(["r1", "r2", "r3"]));

    // Closing the tab releases what it shows.
    unmount();
    await waitFor(() => expect(calls.released).toEqual(["r1", "r2", "r3", "r4"]));
  });

  it("a page that arrives after the tab closed is released", async () => {
    let answer: (v: unknown) => void = () => undefined;
    const { calls, unmount } = setup({ find: () => new Promise((resolve) => (answer = resolve)) });
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    unmount();
    // The find still running is cancelled by its op id.
    await waitFor(() => expect(calls.cancels).toEqual([calls.finds[0]!.opId]));
    await act(async () => answer(resultView("late")));
    await waitFor(() => expect(calls.released).toEqual(["late"]));
  });

  it("a user limit is honoured across pages: later pages ask only for what is left", async () => {
    const { calls } = setup(
      { find: (n) => resultView(`r${n + 1}`, { total_buffered: n === 0 ? 500 : 300, page: page({ has_more: n === 0 }) }) },
      { skip: 10, limit: 800 },
    );
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    expect(calls.finds[0]!.req).toMatchObject({ skip: 10, limit: 800 });
    await user.click(await screen.findByRole("button", { name: t("mongo.result.next") }));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.finds[1]!.req).toMatchObject({ skip: 510, limit: 300 });
    expect(await screen.findByText(t("mongo.result.range", { from: 501, to: 800 }))).toBeInTheDocument();
    expect(button(t("mongo.result.next"))).toBeDisabled();
  });

  it.each(["safety.read_only_blocked", "mongo.view_read_only", "mongo.result_reshaped", "edit.missing_key"])(
    "MongoCollectionTab_read_only_view_disables_edit (%s)",
    async (reason) => {
      const { calls } = setup({ find: () => resultView("r1", { read_only_reason: reason }) });
      const user = userEvent.setup();
      await waitFor(() => expect(calls.finds).toHaveLength(1));
      // The reason, worded by the error mapping.
      expect(await screen.findByText(t(`errors.${reason}`))).toBeInTheDocument();
      // No way to write from this result: no insert, edit or delete, and cells do not open an editor.
      fireEvent.click(screen.getByRole("rowheader", { name: "1" }));
      expect(screen.queryByRole("button", { name: t("mongo.doc.insert") })).toBeNull();
      expect(screen.queryByRole("button", { name: t("mongo.doc.edit") })).toBeNull();
      expect(screen.queryByRole("button", { name: t("mongo.doc.delete") })).toBeNull();
      fireEvent.doubleClick(nameCell(0));
      await Promise.resolve();
      expect(screen.queryByRole("dialog")).toBeNull();
      // Nor from the JSON view.
      await user.click(button(t("mongo.result.json")));
      expect(screen.getByRole("tree", { name: t("mongo.json.tree") })).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: t("mongo.doc.edit") })).toBeNull();
      expect(calls.writes).toHaveLength(0);
      expect(calls.texts).toHaveLength(0);
    },
  );

  it("an editable result offers insert, edit (one document) and delete (any selected)", async () => {
    const { calls } = setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    expect(await screen.findByRole("button", { name: t("mongo.doc.insert") })).toBeEnabled();
    expect(button(t("mongo.doc.edit"))).toBeDisabled();
    expect(button(t("mongo.doc.delete"))).toBeDisabled();
    fireEvent.click(screen.getByRole("rowheader", { name: "1" }));
    expect(button(t("mongo.doc.edit"))).toBeEnabled();
    fireEvent.click(screen.getByRole("rowheader", { name: "2" }), { ctrlKey: true });
    expect(button(t("mongo.doc.edit"))).toBeDisabled();
    expect(button(t("mongo.doc.delete"))).toBeEnabled();
  });

  it("paging clears the selection: Delete never reaches the next page's documents", async () => {
    const { calls } = setup({ find: (n) => resultView(`r${n + 1}`, { page: page({ has_more: n === 0 }) }) });
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await screen.findByRole("button", { name: t("mongo.doc.insert") });
    fireEvent.click(screen.getByRole("rowheader", { name: "1" }));
    expect(button(t("mongo.doc.delete"))).toBeEnabled();
    await user.click(button(t("mongo.result.next")));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    // The next page is shown (the first page's result is released).
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
    expect(button(t("mongo.doc.delete"))).toBeDisabled();
    expect(button(t("mongo.doc.edit"))).toBeDisabled();
    expect(calls.writes).toHaveLength(0);
  });

  it("export_menu_calls_mongo_export", async () => {
    const { calls } = setup();
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await user.click(await screen.findByRole("button", { name: t("mongo.export.button") }));
    // A collection result is one page: the menu and the status say so.
    expect(await screen.findByRole("menuitem", { name: "Export this page (JSON)…" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Export this page (CSV)…" })).toBeInTheDocument();
    await user.click(screen.getByRole("menuitem", { name: t("mongo.export.json_page") }));
    await waitFor(() => expect(calls.exports).toEqual([{ resultId: "r1", format: "json", path: "/home/me/orders.json" }]));
    expect(await screen.findByText("Exported 3 documents (this page)")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("mongo.export.button") }));
    await user.click(await screen.findByRole("menuitem", { name: t("mongo.export.csv_page") }));
    await waitFor(() => expect(calls.exports).toHaveLength(2));
    expect(calls.exports[1]).toMatchObject({ resultId: "r1", format: "csv" });
    // Vietnamese wording too.
    await act(() => i18n.changeLanguage("vi"));
    await user.click(screen.getByRole("button", { name: i18n.getFixedT("vi")("mongo.export.button") }));
    expect(await screen.findByRole("menuitem", { name: "Xuất trang này (JSON)…" })).toBeInTheDocument();
    expect(screen.getByText("Đã xuất 3 document (trang này)")).toBeInTheDocument();
  });

  it("switches between the table and the JSON tree", async () => {
    const { calls } = setup();
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await screen.findByRole("rowheader", { name: "1" });
    await user.click(button(t("mongo.result.json")));
    expect(screen.getAllByRole("treeitem")).toHaveLength(3);
    await user.click(button(t("mongo.result.table")));
    expect(screen.getByRole("rowheader", { name: "3" })).toBeInTheDocument();
  });
  it("survives StrictMode's mount-unmount-mount: the first page is neither cancelled nor released", async () => {
    const calls = mockMongo();
    const tab: Tab = { id: "t1", kind: "mongo_collection", title: "orders", connId: "m1", database: "shop", target, mongoState: defaultTabState(target) };
    useTabs.setState({ tabs: [tab], activeId: "t1" });
    renderWithProviders(
      <StrictMode>
        <MongoCollectionTab tab={tab} />
      </StrictMode>,
    );
    expect(await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }))).toBeInTheDocument();
    expect(calls.finds).toHaveLength(1);
    expect(calls.cancels).toEqual([]);
    expect(calls.released).toEqual([]);
  });

  it("a cell edit goes through the gate as SetFields and the page is read again", async () => {
    const { calls } = setup();
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await screen.findByRole("button", { name: t("mongo.doc.insert") });
    fireEvent.doubleClick(nameCell(0));
    const dialog = await screen.findByRole("dialog");
    const field = within(dialog).getByRole("textbox", { name: t("mongo.grid.value") });
    await user.clear(field);
    await user.type(field, "Bob");
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    await user.click(await within(dialog).findByRole("button", { name: t("mongo.write.save") }));
    await waitFor(() => expect(calls.writes).toEqual([{ op: { t: "set_fields", v: { id: OID1, set: [["name", '"Bob"']], unset: [] } }, confirmToken: null }]));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(await screen.findByText(t("mongo.write.saved"))).toBeInTheDocument();
  });
  it("the JSON tree never shows a deleted document's fields under another _id", async () => {
    // After the delete, the page holds documents 2 and 3 only.
    const { calls } = setup({
      find: (n) => (n === 0 ? resultView("r1") : resultView("r2", { page: page({ rows: rows().slice(1) }) })),
      write: (n) =>
        n === 0
          ? { kind: "needs_confirmation", token: "tok", items: [{ statement_index: 0, sql_preview: "db.orders.deleteMany(…)", reason: { kind: "prod_write" }, type_name: null, ddl: null }] }
          : { kind: "done", value: { result: { t: "deleted", v: { count: 1 } }, warnings: [] } },
    });
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await screen.findByRole("button", { name: t("mongo.doc.insert") });
    await user.click(button(t("mongo.result.json")));
    const doc1 = () => screen.getByRole("treeitem", { name: t("mongo.json.document", { n: 1 }) });
    await user.click(within(doc1()).getAllByRole("button", { name: t("mongo.json.expand") })[0]!);
    expect(doc1()).toHaveTextContent('"Ana"');
    // Select document 1 in the tree and delete it.
    // (Its summary line comes first; the open document repeats the _id as a field.)
    await user.click(within(doc1()).getAllByText('ObjectId("65a1b2c3d4e5f60718293a01")')[0]!);
    await user.click(button(t("mongo.doc.delete")));
    await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    await waitFor(() => expect(doc1()).toHaveTextContent('ObjectId("65a1b2c3d4e5f60718293a02")'));
    expect(calls.writes[0]!.op).toEqual({ t: "delete_by_ids", v: { ids: [OID1] } });
    // Document 2 now comes first: closed, and nothing of the deleted document is shown.
    expect(doc1()).toHaveAttribute("aria-expanded", "false");
    expect(screen.getByRole("tree", { name: t("mongo.json.tree") })).not.toHaveTextContent("Ana");
    expect(screen.getAllByRole("treeitem")).toHaveLength(2);
  });

  it("an open document shows the new page's contents, not the old ones, after paging", async () => {
    // Page 2 starts with the same _id (the collection changed between reads) and other values.
    const changed = DOC1.replace('"Ana"', '"Eva"');
    const { calls } = setup({
      find: (n) =>
        n === 0
          ? resultView("r1", { page: page({ has_more: true }) })
          : resultView("r2", { page: page({ rows: [{ ...rows()[0]!, ejson: changed }] }) }),
    });
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }));
    await user.click(button(t("mongo.result.json")));
    const doc1 = () => screen.getByRole("treeitem", { name: t("mongo.json.document", { n: 1 }) });
    const expandDoc1 = () => user.click(within(doc1()).getAllByRole("button", { name: t("mongo.json.expand") })[0]!);
    await expandDoc1();
    expect(doc1()).toHaveTextContent('"Ana"');
    await user.click(button(t("mongo.result.next")));
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
    await waitFor(() => expect(screen.getAllByRole("treeitem")).toHaveLength(1));
    // A new result starts closed; opened, it shows that result's document.
    expect(doc1()).toHaveAttribute("aria-expanded", "false");
    await expandDoc1();
    expect(doc1()).toHaveTextContent('"Eva"');
    expect(doc1()).not.toHaveTextContent('"Ana"');
  });

  it("switches to the index manager and back; the shown page is kept", async () => {
    const { calls } = setup({ indexes: () => [{ name: "_id_", keys: '{"_id":{"$numberInt":"1"}}', unique: false, sparse: false, ttl_secs: null }] });
    const user = userEvent.setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }));
    await user.click(button(t("mongo.index.title")));
    expect(useTabs.getState().tabs[0]!.mongoView).toBe("indexes");
    expect(await screen.findByRole("cell", { name: "_id_" })).toBeInTheDocument();
    expect(calls.indexLists).toEqual([target]);
    await user.click(button(t("mongo.index.documents")));
    expect(await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }))).toBeInTheDocument();
    // The page was neither read again nor released.
    expect(calls.finds).toHaveLength(1);
    expect(calls.released).toEqual([]);
  });
});
