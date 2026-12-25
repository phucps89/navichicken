import { EditorView } from "@codemirror/view";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { i18n } from "@/i18n";
import type { IndexInfo_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { IndexManager } from "./IndexManager";
import { ipcError, type MockOptions, mockMongo, mongoConnection, t, target } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

const ID_INDEX: IndexInfo_Serialize = { name: "_id_", keys: '{"_id":{"$numberInt":"1"}}', unique: false, sparse: false, ttl_secs: null };
const STATUS_INDEX: IndexInfo_Serialize = { name: "status_1", keys: '{"status":{"$numberInt":"1"}}', unique: true, sparse: false, ttl_secs: null };
const TTL_INDEX: IndexInfo_Serialize = { name: "created_1", keys: '{"created":{"$numberInt":"-1"}}', unique: false, sparse: true, ttl_secs: 3600 };

function setup(opts: MockOptions = {}) {
  const calls = mockMongo({ indexes: () => [ID_INDEX, STATUS_INDEX, TTL_INDEX], ...opts });
  const rendered = renderWithProviders(
    <>
      <IndexManager connection={opts.connection ?? mongoConnection()} connId="m1" target={target} />
      <GatedCallHost />
    </>,
  );
  return { calls, ...rendered };
}

const row = (name: string) => screen.getByRole("row", { name: new RegExp(`^${name}\\b`) });
function typeKeys(text: string) {
  const view = EditorView.findFromDOM(screen.getByRole("textbox", { name: t("mongo.index.keys") }))!;
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }));
}

describe("IndexManager", () => {
  it("lists the indexes; the _id index has no drop button", async () => {
    const { calls } = setup();
    await screen.findByRole("cell", { name: "status_1" });
    expect(calls.indexLists).toEqual([target]);
    expect(within(row("status_1")).getByText("{status: 1}")).toBeInTheDocument();
    expect(within(row("status_1")).getByText(t("mongo.index.unique"))).toBeInTheDocument();
    expect(within(row("created_1")).getByText(t("mongo.index.sparse"))).toBeInTheDocument();
    expect(within(row("created_1")).getByText(t("mongo.index.ttl_value", { secs: 3600 }))).toBeInTheDocument();
    expect(within(row("_id_")).queryByRole("button")).toBeNull();
    expect(screen.queryByRole("button", { name: t("mongo.index.drop_label", { name: "_id_" }) })).toBeNull();
    expect(screen.getByRole("button", { name: t("mongo.index.drop_label", { name: "status_1" }) })).toBeInTheDocument();
  });

  it("IndexManager_create_and_drop_with_confirm", async () => {
    const { calls } = setup({
      connection: mongoConnection("Prod"),
      write: (n, op, token) => {
        if (token === null) {
          const preview = op.t === "drop_index" ? 'db.orders.dropIndex("status_1")' : "db.orders.createIndex({qty: -1})";
          return { kind: "needs_confirmation", token: `tok${n}`, items: [{ statement_index: 0, sql_preview: preview, reason: { kind: "prod_write" }, type_name: null, ddl: null }] };
        }
        return op.t === "drop_index"
          ? { kind: "done", value: { result: { t: "index_dropped" }, warnings: [] } }
          : { kind: "done", value: { result: { t: "index_created", v: { name: "qty_ttl" } }, warnings: [] } };
      },
    });
    const user = userEvent.setup();
    await screen.findByRole("cell", { name: "status_1" });

    // Create: keys checked by the backend first, then CreateIndex through the gate (Prod confirms).
    typeKeys("{qty: -1}");
    await user.type(screen.getByRole("textbox", { name: t("mongo.index.name") }), "qty_ttl");
    await user.click(screen.getByRole("checkbox", { name: t("mongo.index.unique") }));
    await user.type(screen.getByRole("textbox", { name: t("mongo.index.ttl") }), "60");
    await user.click(screen.getByRole("button", { name: t("mongo.index.create") }));
    await waitFor(() => expect(calls.checks).toEqual([{ text: "{qty: -1}", what: "index_keys" }]));
    const createDialog = await screen.findByRole("alertdialog");
    expect(within(createDialog).getByText("db.orders.createIndex({qty: -1})")).toBeInTheDocument();
    await user.click(within(createDialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(calls.writes).toHaveLength(2));
    const createOp = { t: "create_index", v: { keys: "{qty: -1}", options: { name: "qty_ttl", unique: true, sparse: false, ttl_secs: 60 } } };
    expect(calls.writes).toEqual([
      { op: createOp, confirmToken: null },
      { op: createOp, confirmToken: "tok0" },
    ]);
    expect(await screen.findByText(t("mongo.index.created", { name: "qty_ttl" }))).toBeInTheDocument();
    // The list is read again.
    await waitFor(() => expect(calls.indexLists).toHaveLength(2));

    // Drop: exactly one dialog, the gate's, with the backend's preview; no dialog of the UI's own.
    await user.click(screen.getByRole("button", { name: t("mongo.index.drop_label", { name: "status_1" }) }));
    const dropDialog = await screen.findByRole("alertdialog");
    expect(screen.getAllByRole("alertdialog")).toHaveLength(1);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(within(dropDialog).getByText('db.orders.dropIndex("status_1")')).toBeInTheDocument();
    expect(calls.writes).toHaveLength(3);
    expect(calls.writes[2]).toEqual({ op: { t: "drop_index", v: { name: "status_1" } }, confirmToken: null });
    await user.click(within(dropDialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(calls.writes).toHaveLength(4));
    expect(calls.writes[3]).toEqual({ op: { t: "drop_index", v: { name: "status_1" } }, confirmToken: "tok2" });
    expect(await screen.findByText(t("mongo.index.dropped", { name: "status_1" }))).toBeInTheDocument();
    await waitFor(() => expect(calls.indexLists).toHaveLength(3));
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });

  it.each(["-1", "1.5", "abc", "1e3"])("a TTL of %s is refused before anything is sent", async (ttl) => {
    const { calls } = setup();
    const user = userEvent.setup();
    await screen.findByRole("cell", { name: "status_1" });
    typeKeys("{created: 1}");
    await user.type(screen.getByRole("textbox", { name: t("mongo.index.ttl") }), ttl);
    await user.click(screen.getByRole("button", { name: t("mongo.index.create") }));
    expect(await screen.findByText(t("mongo.index.ttl_invalid"))).toBeInTheDocument();
    expect(calls.checks).toHaveLength(0);
    expect(calls.writes).toHaveLength(0);
  });

  it("keys the backend cannot read are shown at their position and nothing is created", async () => {
    const { calls } = setup({ check: () => Promise.reject(ipcError("mongo.json_invalid", { line: "1", column: "6" })) });
    const user = userEvent.setup();
    await screen.findByRole("cell", { name: "status_1" });
    typeKeys("{qty: }");
    await user.click(screen.getByRole("button", { name: t("mongo.index.create") }));
    expect(await screen.findByText(`${t("mongo.index.keys")}: ${t("errors.mongo.json_invalid", { line: "1", column: "6" })}`)).toBeInTheDocument();
    expect(calls.checks).toEqual([{ text: "{qty: }", what: "index_keys" }]);
    expect(calls.writes).toHaveLength(0);
  });

  it("a cancelled drop sends nothing more; an empty name and TTL use the defaults", async () => {
    const { calls } = setup({
      write: (_n, op, token) =>
        op.t === "drop_index" && token === null
          ? { kind: "needs_confirmation", token: "tok", items: [{ statement_index: 0, sql_preview: "db.orders.dropIndex(…)", reason: { kind: "prod_write" }, type_name: null, ddl: null }] }
          : { kind: "done", value: { result: { t: "index_created", v: { name: "qty_1" } }, warnings: [] } },
    });
    const user = userEvent.setup();
    await screen.findByRole("cell", { name: "status_1" });
    await user.click(screen.getByRole("button", { name: t("mongo.index.drop_label", { name: "created_1" }) }));
    await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(calls.writes).toHaveLength(1);

    typeKeys("{qty: 1}");
    await user.click(screen.getByRole("button", { name: t("mongo.index.create") }));
    await waitFor(() => expect(calls.writes).toHaveLength(2));
    expect(calls.writes[1]!.op).toEqual({ t: "create_index", v: { keys: "{qty: 1}", options: { name: null, unique: false, sparse: false, ttl_secs: null } } });
  });
});
