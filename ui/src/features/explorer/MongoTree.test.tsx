import { mockIPC } from "@tauri-apps/api/mocks";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { i18n } from "@/i18n";
import type { CollectionInfo, ConnectionView_Serialize, IndexInfo_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { useExplorerUi } from "./explorerStore";
import { MongoTree } from "./MongoTree";

const t = i18n.getFixedT("en");

const docs: ConnectionView_Serialize = {
  config: {
    id: "m1",
    name: "docs",
    kind: "Mongo",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "docs", port: 27017 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

const collections: CollectionInfo[] = [
  { name: "orders", kind: "collection" },
  { name: "paid_orders", kind: "view" },
  { name: "metrics", kind: "time_series" },
];

const index = (name: string): IndexInfo_Serialize => ({ name, keys: "{}", unique: false, sparse: false, ttl_secs: null });

let calls: { cmd: string; args: Record<string, unknown> }[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useTabs.getState().restore("p1", []);
  useExplorerUi.setState({ expanded: {} });
  calls = [];
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    calls.push({ cmd, args: a });
    switch (cmd) {
      case "mongo_list_databases":
        return ["shop", "admin"];
      case "mongo_list_collections":
        return a.db === "shop" ? collections : [];
      case "mongo_list_indexes":
        return [index("_id_"), index("status_1")];
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

const item = (name: string) => screen.getByRole("treeitem", { name });

describe("MongoTree", () => {
  it("MongoTree_lists_collections_views_indexes", async () => {
    const user = userEvent.setup();
    renderWithProviders(<MongoTree connection={docs} depth={1} />);
    const group = screen.getByRole("group", { name: t("explorer.objects_of", { name: "docs" }) });
    expect(await within(group).findByRole("treeitem", { name: "shop" })).toBeInTheDocument();
    expect(item("admin")).toBeInTheDocument();
    // Collections are read when their database is first expanded.
    expect(calls.some((c) => c.cmd === "mongo_list_collections")).toBe(false);

    fireEvent.click(item("shop"));
    expect(await screen.findByRole("treeitem", { name: "orders" })).toBeInTheDocument();
    expect(calls.filter((c) => c.cmd === "mongo_list_collections").map((c) => c.args)).toEqual([{ connId: "m1", db: "shop" }]);
    // One icon per collection kind.
    const kindOf = (name: string) => item(name).querySelector("svg[data-collection-kind]")?.getAttribute("data-collection-kind");
    expect(kindOf("orders")).toBe("collection");
    expect(kindOf("paid_orders")).toBe("view");
    expect(kindOf("metrics")).toBe("time_series");
    // A view has no indexes: it does not expand.
    expect(item("paid_orders")).not.toHaveAttribute("aria-expanded");

    // A collection expands into its indexes, read when that node is expanded.
    fireEvent.click(item("orders"));
    const indexes = await screen.findByRole("treeitem", { name: t("explorer.mongo.indexes") });
    expect(calls.some((c) => c.cmd === "mongo_list_indexes")).toBe(false);
    fireEvent.click(indexes);
    expect(await screen.findByRole("treeitem", { name: "status_1" })).toBeInTheDocument();
    expect(item("_id_")).toBeInTheDocument();
    expect(indexes).toHaveTextContent(t("explorer.mongo.indexes_count", { count: 2 }));
    expect(calls.filter((c) => c.cmd === "mongo_list_indexes").map((c) => c.args)).toEqual([
      { connId: "m1", target: { database: "shop", collection: "orders" } },
    ]);

    // Activating a collection opens its collection tab (once).
    fireEvent.doubleClick(item("orders"));
    const target = { database: "shop", collection: "orders" };
    expect(useTabs.getState().tabs).toEqual([
      expect.objectContaining({ kind: "mongo_collection", connId: "m1", title: "orders", database: "shop", target }),
    ]);
    item("orders").focus();
    await user.keyboard("{Enter}");
    expect(useTabs.getState().tabs).toHaveLength(1);

    // "New query" opens a query tab in find mode on that collection, every time.
    fireEvent.contextMenu(item("metrics"));
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.new_query") }));
    fireEvent.contextMenu(item("metrics"));
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.new_query") }));
    const queries = useTabs.getState().tabs.filter((tab) => tab.kind === "mongo_query");
    expect(queries).toHaveLength(2);
    const metrics = { database: "shop", collection: "metrics" };
    expect(queries[0]).toMatchObject({ connId: "m1", database: "shop", target: metrics, mongoState: { mode: "find", target: metrics } });
    expect(queries.map((q) => q.title)).toEqual([
      t("tabs.mongo_query_title", { n: 1, collection: "metrics" }),
      t("tabs.mongo_query_title", { n: 2, collection: "metrics" }),
    ]);

    // A view opens its documents too.
    fireEvent.doubleClick(item("paid_orders"));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ kind: "mongo_collection", target: { database: "shop", collection: "paid_orders" } });
  });

  it("an index node opens the collection tab on its indexes", async () => {
    const user = userEvent.setup();
    renderWithProviders(<MongoTree connection={docs} depth={1} />);
    fireEvent.click(await screen.findByRole("treeitem", { name: "shop" }));
    fireEvent.click(await screen.findByRole("treeitem", { name: "orders" }));
    fireEvent.click(await screen.findByRole("treeitem", { name: t("explorer.mongo.indexes") }));
    fireEvent.contextMenu(await screen.findByRole("treeitem", { name: "status_1" }));
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.manage_indexes") }));
    const target = { database: "shop", collection: "orders" };
    expect(useTabs.getState().tabs).toEqual([expect.objectContaining({ kind: "mongo_collection", target, mongoView: "indexes" })]);
    // The tab already open is switched to its indexes, not opened twice.
    useTabs.getState().update(useTabs.getState().tabs[0]!.id, { mongoView: "documents" });
    fireEvent.contextMenu(screen.getByRole("treeitem", { name: t("explorer.mongo.indexes_count", { count: 2 }) }));
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.manage_indexes") }));
    expect(useTabs.getState().tabs).toEqual([expect.objectContaining({ kind: "mongo_collection", target, mongoView: "indexes" })]);
  });

  it("an empty database says so; a failure is shown", async () => {
    renderWithProviders(<MongoTree connection={docs} depth={1} />);
    fireEvent.click(await screen.findByRole("treeitem", { name: "admin" }));
    expect(await screen.findByText(t("explorer.empty"))).toBeInTheDocument();

    mockIPC(() => {
      throw { code: "mongo.unauthorized", params: {}, detail: null };
    });
    fireEvent.contextMenu(item("admin"));
    await userEvent.click(await screen.findByRole("menuitem", { name: t("explorer.menu.refresh") }));
    await waitFor(() => expect(screen.getAllByRole("alert")[0]).toHaveTextContent(t("errors.mongo.unauthorized")));
  });
});
