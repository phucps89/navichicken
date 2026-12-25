import { EditorView } from "@codemirror/view";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { type Tab, useTabs } from "@/app/tabsStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { MongoQueryTab } from "./MongoQueryTab";
import { defaultTabState, type MongoTabState } from "./mongoTabState";
import { COLUMNS, ipcError, type MockOptions, mockMongo, mongoConnection, OID1, page, resultView, t, target } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

function setup(opts: MockOptions = {}, state: Partial<MongoTabState> = {}) {
  const calls = mockMongo(opts);
  const tab: Tab = {
    id: "q1",
    kind: "mongo_query",
    title: "Query 1 · orders",
    connId: "m1",
    database: "shop",
    target,
    mongoState: { ...defaultTabState(target), ...state },
  };
  useTabs.setState({ tabs: [tab], activeId: "q1" });
  const rendered = renderWithProviders(
    <>
      <MongoQueryTab tab={tab} />
      <GatedCallHost />
    </>,
  );
  return { calls, ...rendered };
}

const button = (name: string) => screen.getByRole("button", { name });
const editor = (name: string) => EditorView.findFromDOM(screen.getByRole("textbox", { name }))!;
function typeIn(name: string, text: string) {
  const view = editor(name);
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }));
}
const tabNow = () => useTabs.getState().tabs[0]!;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const MERGE = '[{$match: {status: "paid"}}, {$merge: {into: "paid"}}]';
const confirmItem = (preview: string) => ({ statement_index: 0, sql_preview: preview, reason: { kind: "prod_write" }, type_name: null, ddl: null });

describe("MongoQueryTab", () => {
  it("MongoQueryTab_find_and_aggregate_modes_run", async () => {
    const { calls } = setup();
    const user = userEvent.setup();
    // An editor tab runs nothing until asked.
    await screen.findByRole("button", { name: t("mongo.query.run") });
    expect(calls.finds).toHaveLength(0);

    typeIn(t("mongo.query.filter"), '{status: "paid"}');
    await user.click(button(t("mongo.query.run")));
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    // Recorded in the history: the editor's origin; the whole result is buffered.
    expect(calls.finds[0]).toMatchObject({ origin: "editor", req: { target, filter: '{status: "paid"}', projection: "", sort: "", skip: 0, limit: null } });
    expect(calls.finds[0]!.opId).toMatch(UUID);
    expect(await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }))).toBeInTheDocument();

    // Aggregate mode: the mode is part of the tab's (autosaved) state.
    await user.click(button(t("mongo.editor.aggregate")));
    expect(tabNow().mongoState!.mode).toBe("aggregate");
    expect(screen.queryByRole("textbox", { name: t("mongo.query.filter") })).toBeNull();
    typeIn(t("mongo.editor.pipeline"), '[{$group: {_id: "$status", n: {$sum: 1}}}]');
    expect(tabNow().mongoState!.pipeline).toBe('[{$group: {_id: "$status", n: {$sum: 1}}}]');
    await user.click(button(t("mongo.query.run")));
    await waitFor(() => expect(calls.aggregates).toHaveLength(1));
    // The pipeline is checked first, then run behind the gate (no token the first time) with a new op id.
    expect(calls.checks).toContainEqual({ text: '[{$group: {_id: "$status", n: {$sum: 1}}}]', what: "pipeline" });
    expect(calls.aggregates[0]).toMatchObject({ req: { target, pipeline: '[{$group: {_id: "$status", n: {$sum: 1}}}]' }, confirmToken: null });
    expect(calls.aggregates[0]!.opId).toMatch(UUID);
    expect(calls.aggregates[0]!.opId).not.toBe(calls.finds[0]!.opId);
    // The find's result is released before the aggregate's is shown.
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
    // A pipeline's output is never the stored documents: the reason is shown and nothing can be written.
    expect(await screen.findByText(t("errors.mongo.result_reshaped"))).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t("mongo.doc.insert") })).toBeNull();
    expect(screen.queryByRole("button", { name: t("mongo.doc.edit") })).toBeNull();
    expect(screen.queryByRole("button", { name: t("mongo.doc.delete") })).toBeNull();
  });

  it("an invalid pipeline is shown at its position and nothing runs", async () => {
    const { calls } = setup({ check: () => Promise.reject(ipcError("mongo.json_invalid", { line: "1", column: "9" })) }, { mode: "aggregate", pipeline: "[{$match: }]" });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    expect(await screen.findByText(`${t("mongo.editor.pipeline_short")}: ${t("errors.mongo.json_invalid", { line: "1", column: "9" })}`)).toBeInTheDocument();
    expect(calls.aggregates).toHaveLength(0);
  });

  it("MongoQueryTab_cancel_calls_mongo_cancel_with_op_id", async () => {
    let answer: (v: unknown) => void = () => undefined;
    const { calls } = setup({ find: (n) => (n === 0 ? new Promise((resolve) => (answer = resolve)) : resultView(`r${n + 1}`)) });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    // While it runs, a second Run cannot start (it would need a second op id at once).
    expect(button(t("mongo.query.run"))).toBeDisabled();
    await user.click(button(t("mongo.query.cancel")));
    await waitFor(() => expect(calls.cancels).toEqual([calls.finds[0]!.opId]));
    await act(async () => answer(Promise.reject(ipcError("run.cancelled"))));
    await waitFor(() => expect(button(t("mongo.query.run"))).toBeEnabled());
    // The next run has its own op id; nothing was released (nothing was shown).
    await user.click(button(t("mongo.query.run")));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.finds[1]!.opId).toMatch(UUID);
    expect(calls.finds[1]!.opId).not.toBe(calls.finds[0]!.opId);
    expect(calls.released).toEqual([]);
  });

  it("a running aggregate is cancelled by its own op id", async () => {
    let answer: (v: unknown) => void = () => undefined;
    const { calls } = setup({ aggregate: () => new Promise((resolve) => (answer = resolve)) }, { mode: "aggregate", pipeline: "[]" });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await waitFor(() => expect(calls.aggregates).toHaveLength(1));
    expect(button(t("mongo.query.run"))).toBeDisabled();
    await user.click(button(t("mongo.query.cancel")));
    await waitFor(() => expect(calls.cancels).toEqual([calls.aggregates[0]!.opId]));
    await act(async () => answer({ kind: "done", value: resultView("late") }));
    await waitFor(() => expect(button(t("mongo.query.run"))).toBeEnabled());
  });

  it("MongoQueryTab_merge_pipeline_goes_through_confirmation", async () => {
    const { calls } = setup(
      {
        connection: mongoConnection("Prod"),
        aggregate: (n) =>
          n === 0
            ? { kind: "needs_confirmation", token: "tok", items: [confirmItem('db.orders.aggregate([{$match: {status: "paid"}}, {$merge: {into: "paid"}}])')] }
            : { kind: "done", value: resultView("a2", { read_only_reason: "mongo.result_reshaped" }) },
      },
      { mode: "aggregate", pipeline: MERGE },
    );
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    // The backend classified it as a write: its confirmation, with its preview; nothing ran yet.
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText('db.orders.aggregate([{$match: {status: "paid"}}, {$merge: {into: "paid"}}])')).toBeInTheDocument();
    expect(calls.aggregates).toHaveLength(1);
    await user.click(within(dialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(calls.aggregates).toHaveLength(2));
    // Sent again with the token, under a new op id (an op id is never used twice).
    expect(calls.aggregates[1]).toMatchObject({ req: { target, pipeline: MERGE }, confirmToken: "tok" });
    expect(calls.aggregates[1]!.opId).toMatch(UUID);
    expect(calls.aggregates[1]!.opId).not.toBe(calls.aggregates[0]!.opId);
    expect(await screen.findByText(t("errors.mongo.result_reshaped"))).toBeInTheDocument();
  });

  it("a cancelled confirmation runs nothing; a read-only connection's $merge is blocked", async () => {
    const { calls } = setup(
      {
        aggregate: (n) =>
          n === 0 ? { kind: "needs_confirmation", token: "tok", items: [confirmItem("db.orders.aggregate(…)")] } : { kind: "blocked", code: "safety.read_only_blocked" },
      },
      { mode: "aggregate", pipeline: MERGE },
    );
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(calls.aggregates).toHaveLength(1);
    expect(button(t("mongo.query.run"))).toBeEnabled();

    await user.click(button(t("mongo.query.run")));
    expect(await screen.findByText(t("errors.safety.read_only_blocked"))).toBeInTheDocument();
    expect(calls.aggregates).toHaveLength(2);
    expect(calls.aggregates[1]!.confirmToken).toBeNull();
    expect(screen.queryByText(t("mongo.result.range", { from: 1, to: 3 }))).toBeNull();
  });

  it("explain uses the chosen verbosity, cannot be cancelled and shows the winning plan", async () => {
    let answer: (v: unknown) => void = () => undefined;
    const { calls } = setup({ explain: () => new Promise((resolve) => (answer = resolve)) }, { filter: "{qty: 5}" });
    const user = userEvent.setup();
    await user.selectOptions(await screen.findByRole("combobox", { name: t("mongo.explain.verbosity") }), "execution_stats");
    await user.click(button(t("mongo.explain.button")));
    await waitFor(() => expect(calls.explains).toHaveLength(1));
    expect(calls.explains[0]).toEqual({
      target: { t: "find", v: { target, filter: "{qty: 5}", projection: "", sort: "", skip: 0, limit: null } },
      verbosity: "execution_stats",
    });
    // No op id, so no Cancel: the tab says so.
    expect(screen.getByText(t("mongo.explain.not_cancellable"))).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t("mongo.query.cancel") })).toBeNull();
    expect(button(t("mongo.explain.button"))).toBeDisabled();
    await act(async () =>
      answer(
        JSON.stringify({
          queryPlanner: { winningPlan: { stage: "FETCH", inputStage: { stage: "IXSCAN", indexName: "qty_1" } } },
          executionStats: { nReturned: 2, executionTimeMillis: 4, executionStages: { stage: "FETCH", nReturned: 2, inputStage: { stage: "IXSCAN", indexName: "qty_1", nReturned: 2 } } },
        }),
      ),
    );
    const dialog = await screen.findByRole("dialog", { name: t("mongo.explain.title") });
    expect(within(dialog).getAllByRole("treeitem")).toHaveLength(2);
    expect(within(dialog).getByText("IXSCAN")).toBeInTheDocument();

    // Aggregate mode explains the pipeline.
    await user.keyboard("{Escape}");
    await user.click(button(t("mongo.editor.aggregate")));
    await user.click(button(t("mongo.explain.button")));
    await waitFor(() => expect(calls.explains).toHaveLength(2));
    expect(calls.explains[1]).toEqual({ target: { t: "aggregate", v: { target, pipeline: "[]" } }, verbosity: "execution_stats" });
  });

  it("pages through the buffered result and releases it when the tab closes", async () => {
    const { calls, unmount } = setup({
      find: () => resultView("r1", { total_buffered: 1200, truncated: true, page: page({ has_more: true }) }),
      fetchDocs: (offset) => page({ has_more: offset + 500 < 1200 }),
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    expect(await screen.findByText(t("mongo.result.range", { from: 1, to: 3 }))).toBeInTheDocument();
    // The buffer cap was hit: the result says it is partial.
    expect(screen.getByText(t("mongo.result.truncated"))).toBeInTheDocument();
    await user.click(button(t("mongo.result.next")));
    await waitFor(() => expect(calls.fetches).toEqual([{ resultId: "r1", offset: 500, limit: 500 }]));
    expect(await screen.findByText(t("mongo.result.range", { from: 501, to: 503 }))).toBeInTheDocument();
    await user.click(button(t("mongo.result.previous")));
    await waitFor(() => expect(calls.fetches[1]).toEqual({ resultId: "r1", offset: 0, limit: 500 }));
    // Paging reads the same result: nothing is released, nothing is run again.
    expect(calls.released).toEqual([]);
    expect(calls.finds).toHaveLength(1);
    unmount();
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
  });

  it("paging clears the selection: Delete and Edit never reach the next page's documents", async () => {
    const { calls } = setup({
      find: () => resultView("r1", { total_buffered: 1200, page: page({ has_more: true }) }),
      fetchDocs: (offset) => page({ has_more: offset + 500 < 1200 }),
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await screen.findByRole("button", { name: t("mongo.doc.insert") });
    fireEvent.click(screen.getByRole("rowheader", { name: "1" }));
    fireEvent.click(screen.getByRole("rowheader", { name: "2" }), { ctrlKey: true });
    expect(button(t("mongo.doc.delete"))).toBeEnabled();
    await user.click(button(t("mongo.result.next")));
    expect(await screen.findByText(t("mongo.result.range", { from: 501, to: 503 }))).toBeInTheDocument();
    // Same result, next page: nothing is selected there.
    expect(button(t("mongo.doc.delete"))).toBeDisabled();
    expect(button(t("mongo.doc.edit"))).toBeDisabled();
    await user.click(button(t("mongo.doc.delete")));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(calls.writes).toHaveLength(0);
  });

  it("a result that arrives after the tab closed is released, and the running find cancelled", async () => {
    let answer: (v: unknown) => void = () => undefined;
    const { calls, unmount } = setup({ find: () => new Promise((resolve) => (answer = resolve)) });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    unmount();
    await waitFor(() => expect(calls.cancels).toEqual([calls.finds[0]!.opId]));
    await act(async () => answer(resultView("late")));
    await waitFor(() => expect(calls.released).toEqual(["late"]));
  });

  it("an editable find result is edited through the gate (SetFields), then run again", async () => {
    const { calls } = setup();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await screen.findByRole("button", { name: t("mongo.doc.insert") });
    const nameCell = within(screen.getAllByRole("row")[1]!).getAllByRole("cell")[COLUMNS.indexOf("name")]!;
    fireEvent.doubleClick(nameCell);
    const dialog = await screen.findByRole("dialog");
    const field = within(dialog).getByRole("textbox", { name: t("mongo.grid.value") });
    await user.clear(field);
    await user.type(field, "Bob");
    await user.click(within(dialog).getByRole("button", { name: t("mongo.write.review") }));
    await user.click(await within(dialog).findByRole("button", { name: t("mongo.write.save") }));
    await waitFor(() => expect(calls.writes).toEqual([{ op: { t: "set_fields", v: { id: OID1, set: [["name", '"Bob"']], unset: [] } }, confirmToken: null }]));
    // Read again with a new op id; the old result is released.
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.finds[1]!.origin).toBe("editor");
    expect(calls.finds[1]!.opId).not.toBe(calls.finds[0]!.opId);
    await waitFor(() => expect(calls.released).toEqual(["r1"]));
  });

  it("the database and collection pickers change the tab's target in one place", async () => {
    const { calls } = setup({
      databases: () => ["shop", "crm"],
      collections: (db) => (db === "crm" ? [{ name: "people", kind: "collection" }, { name: "leads", kind: "collection" }] : [{ name: "orders", kind: "collection" }]),
    });
    const user = userEvent.setup();
    const dbPicker = await screen.findByRole("combobox", { name: t("mongo.editor.database") });
    await screen.findByRole("option", { name: "crm" });
    await user.selectOptions(dbPicker, "crm");
    // Until a collection of crm is chosen the target is unchanged (a tab is stored only with a collection) and nothing runs.
    expect(tabNow().target).toEqual(target);
    expect(screen.queryByRole("button", { name: t("mongo.query.run") })).toBeNull();
    const collPicker = screen.getByRole("combobox", { name: t("mongo.editor.collection") });
    await within(collPicker).findByRole("option", { name: "leads" });
    await user.selectOptions(collPicker, "leads");
    const crmLeads = { database: "crm", collection: "leads" };
    expect(tabNow().target).toEqual(crmLeads);
    expect(tabNow().mongoState!.target).toEqual(crmLeads);
    expect(tabNow().database).toBe("crm");
    await user.click(button(t("mongo.query.run")));
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    expect(calls.finds[0]!.req).toMatchObject({ target: crmLeads });
  });

  it("a shown result is written to its own collection after the pickers moved on", async () => {
    const { calls } = setup({
      databases: () => ["shop", "crm"],
      collections: (db) => (db === "crm" ? [{ name: "leads", kind: "collection" }] : [{ name: "orders", kind: "collection" }]),
      write: () => ({ kind: "done", value: { result: { t: "deleted", v: { count: 1 } }, warnings: [] } }),
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: t("mongo.query.run") }));
    await screen.findByRole("button", { name: t("mongo.doc.insert") });
    await screen.findByRole("option", { name: "crm" });
    await user.selectOptions(screen.getByRole("combobox", { name: t("mongo.editor.database") }), "crm");
    const collPicker = screen.getByRole("combobox", { name: t("mongo.editor.collection") });
    await within(collPicker).findByRole("option", { name: "leads" });
    await user.selectOptions(collPicker, "leads");
    expect(tabNow().target).toEqual({ database: "crm", collection: "leads" });
    fireEvent.click(screen.getByRole("rowheader", { name: "1" }));
    await user.click(button(t("mongo.doc.delete")));
    await waitFor(() => expect(calls.writes).toHaveLength(1));
    expect(calls.writeTargets).toEqual([target]);
  });

  it("⌘/Ctrl+Enter in the pipeline runs it once", async () => {
    const { calls } = setup({}, { mode: "aggregate", pipeline: "[]" });
    const run = await screen.findByRole("button", { name: t("mongo.query.run") });
    await waitFor(() => expect(run).toBeEnabled());
    const view = editor(t("mongo.editor.pipeline"));
    act(() => {
      view.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true, cancelable: true }));
    });
    await waitFor(() => expect(calls.aggregates).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 20));
    expect(calls.aggregates).toHaveLength(1);
  });
});
