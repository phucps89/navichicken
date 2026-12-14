import { EditorView } from "@codemirror/view";
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { type Tab, useTabs } from "@/app/tabsStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { MongoCollectionTab } from "./MongoCollectionTab";
import { defaultTabState, type MongoTabState, serializeTabState } from "./mongoTabState";
import { ipcError, mockMongo, resultView, t, target } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

function setup(state: Partial<MongoTabState> = {}) {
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
  return renderWithProviders(
    <>
      <MongoCollectionTab tab={tab} />
      <GatedCallHost />
    </>,
  );
}

const field = (name: string) => EditorView.findFromDOM(screen.getByRole("textbox", { name }))!;
function typeIn(name: string, text: string) {
  const view = field(name);
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }));
}
const tabState = () => useTabs.getState().tabs[0]!.mongoState!;

describe("QueryBar", () => {
  it("QueryBar_runs_with_filter_projection_sort_skip_limit", async () => {
    const calls = mockMongo();
    const user = userEvent.setup();
    setup();
    // The collection's first page is read when the tab opens.
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    expect(calls.finds[0]).toMatchObject({ origin: "collection", req: { target, filter: "", projection: "", sort: "", skip: 0, limit: null } });

    typeIn(t("mongo.query.filter"), '{status: "paid"}');
    typeIn(t("mongo.query.projection"), "{name: 1}");
    typeIn(t("mongo.query.sort"), "{qty: -1}");
    await user.type(screen.getByRole("textbox", { name: t("mongo.query.skip") }), "10");
    await user.type(screen.getByRole("textbox", { name: t("mongo.query.limit") }), "20");
    await user.click(screen.getByRole("button", { name: t("mongo.query.run") }));

    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.checks).toEqual([
      { text: '{status: "paid"}', what: "filter" },
      { text: "{name: 1}", what: "projection" },
      { text: "{qty: -1}", what: "sort" },
    ]);
    expect(calls.finds[1]).toMatchObject({
      origin: "collection",
      req: { target, filter: '{status: "paid"}', projection: "{name: 1}", sort: "{qty: -1}", skip: 10, limit: 20 },
    });

    // ⌘/Ctrl+Enter in a field runs too.
    act(() => {
      field(t("mongo.query.filter")).contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, metaKey: true, bubbles: true, cancelable: true }));
    });
    await waitFor(() => expect(calls.finds).toHaveLength(3));
  });

  it("QueryBar_shows_json_error_position", async () => {
    const calls = mockMongo({
      check: (_text, what) => {
        if (what === "filter") throw ipcError("mongo.json_invalid", { what: "filter", line: "1", column: "9" });
        return null;
      },
    });
    const user = userEvent.setup();
    setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    typeIn(t("mongo.query.filter"), "{status: }");
    await user.click(screen.getByRole("button", { name: t("mongo.query.run") }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(t("mongo.query.filter"));
    expect(alert).toHaveTextContent(t("errors.mongo.json_invalid", { line: "1", column: "9" }));
    // Nothing ran.
    expect(calls.finds).toHaveLength(1);
  });

  it("QueryBar_state_saved_in_tab_state", async () => {
    const calls = mockMongo();
    const user = userEvent.setup();
    setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    typeIn(t("mongo.query.filter"), "{a: 1}");
    typeIn(t("mongo.query.sort"), "{b: -1}");
    await user.type(screen.getByRole("textbox", { name: t("mongo.query.skip") }), "5");
    await user.type(screen.getByRole("textbox", { name: t("mongo.query.limit") }), "50");
    // Written to the tab's state as typed (autosave stores that), without running.
    expect(tabState()).toMatchObject({ filter: "{a: 1}", sort: "{b: -1}", skip: 5, limit: 50, target });
    expect(useTabs.getState().tabs[0]!.target).toEqual(target);
    expect(JSON.parse(serializeTabState(tabState()))).toMatchObject({ filter: "{a: 1}", sort: "{b: -1}", skip: 5, limit: 50 });
    // Clearing the limit means no limit.
    await user.clear(screen.getByRole("textbox", { name: t("mongo.query.limit") }));
    expect(tabState().limit).toBeNull();
    expect(calls.finds).toHaveLength(1);
  });

  it("a restored tab shows its query and runs it", async () => {
    const calls = mockMongo();
    setup({ filter: '{status: "paid"}', sort: "{qty: 1}", skip: 3, limit: 7 });
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    expect(field(t("mongo.query.filter")).state.doc.toString()).toBe('{status: "paid"}');
    expect(screen.getByRole("textbox", { name: t("mongo.query.skip") })).toHaveValue("3");
    expect(screen.getByRole("textbox", { name: t("mongo.query.limit") })).toHaveValue("7");
    expect(calls.finds[0]!.req).toMatchObject({ filter: '{status: "paid"}', sort: "{qty: 1}", skip: 3, limit: 7 });
  });

  it("Cancel stops the running find by its op_id; every run has a new op_id", async () => {
    let release: (v: unknown) => void = () => undefined;
    const calls = mockMongo({
      find: (n) =>
        n === 0
          ? new Promise((_resolve, reject) => {
              release = reject;
            })
          : resultView(`r${n + 1}`),
    });
    const user = userEvent.setup();
    setup();
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    // While it runs, Run is held back (an op id is never reused, two runs never overlap).
    expect(screen.getByRole("button", { name: t("mongo.query.run") })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: t("mongo.query.cancel") }));
    expect(calls.cancels).toEqual([calls.finds[0]!.opId]);
    expect(calls.finds[0]!.opId).toMatch(/^[0-9a-f-]{36}$/);
    act(() => release(ipcError("db.query_canceled")));
    await waitFor(() => expect(screen.getByRole("button", { name: t("mongo.query.run") })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: t("mongo.query.run") }));
    await waitFor(() => expect(calls.finds).toHaveLength(2));
    expect(calls.finds[1]!.opId).not.toBe(calls.finds[0]!.opId);
  });

  it("Count counts the documents the filter selects", async () => {
    const calls = mockMongo();
    const user = userEvent.setup();
    setup({ filter: "{a: 1}" });
    await waitFor(() => expect(calls.finds).toHaveLength(1));
    await user.click(screen.getByRole("button", { name: t("mongo.query.count") }));
    expect(await screen.findByText(t("mongo.query.counted", { count: 42 }))).toBeInTheDocument();
    expect(calls.counts).toEqual([{ filter: "{a: 1}" }]);
  });
});
