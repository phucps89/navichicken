import { mockIPC } from "@tauri-apps/api/mocks";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { SavedQuery_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ConnectionSavedQueries, DatabaseSavedQueries, SavedQueryDialogs, UnboundSavedQueries } from "./SavedQueriesPanel";
import { resavedDatabase } from "./useSaveQueryFromTab";

const t = i18n.getFixedT("en");

const bound: SavedQuery_Serialize = {
  id: "q-1",
  name: "Đơn hàng",
  connection_id: "c1",
  database: "crm",
  sql: "SELECT * FROM orders",
  updated_at: "2026-12-12T10:00:00Z",
};
const free: SavedQuery_Serialize = { ...bound, id: "q-2", name: "Chung", connection_id: null, database: null, sql: "SELECT 2" };

let queries: SavedQuery_Serialize[];
let connections: unknown[];
let saved: SavedQuery_Serialize[];
let deleted: string[];

function Tree() {
  return (
    <div>
      <ConnectionSavedQueries connId="c1" depth={0} />
      <UnboundSavedQueries />
      <SavedQueryDialogs />
    </div>
  );
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  queries = [bound, free];
  connections = [{ config: { id: "c1", name: "shop-dev", default_database: "shop" } }];
  saved = [];
  deleted = [];
  useTabs.getState().restore("p1", []);
  useSessions.getState().reset();
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return connections;
      case "list_saved_queries":
        return queries;
      case "save_query": {
        const q = a.query as SavedQuery_Serialize;
        saved.push(q);
        queries = queries.map((x) => (x.id === q.id ? q : x));
        return null;
      }
      case "delete_saved_query":
        deleted.push(a.id as string);
        queries = queries.filter((x) => x.id !== a.id);
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("saved queries in the tree", () => {
  it("double-click opens a new tab with the text on the bound connection", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.title")));
    await user.dblClick(await screen.findByText("Đơn hàng"));
    expect(useTabs.getState().tabs).toMatchObject([
      { kind: "sql", title: "Đơn hàng", connId: "c1", database: "crm", content: "SELECT * FROM orders", savedQueryId: "q-1" },
    ]);
    // Opening it again shows the tab that already holds it.
    await user.dblClick(screen.getByText("Đơn hàng"));
    expect(useTabs.getState().tabs).toHaveLength(1);

    // Queries bound to no connection sit in their own folder.
    await user.click(screen.getByText(t("saved.unbound")));
    expect(screen.getByText("Chung")).toBeInTheDocument();
  });

  it("renames a query from the context menu", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.title")));
    fireEvent.contextMenu(await screen.findByText("Đơn hàng"));
    await user.click(await screen.findByRole("menuitem", { name: t("saved.menu.rename") }));
    const dialog = await screen.findByRole("dialog", { name: t("saved.rename_title") });
    const input = within(dialog).getByRole("textbox", { name: t("saved.name") });
    expect(input).toHaveValue("Đơn hàng");
    await user.clear(input);
    await user.type(input, "Đơn mới");
    await user.click(within(dialog).getByRole("button", { name: t("common.save") }));
    await waitFor(() => expect(saved).toHaveLength(1));
    expect(saved[0]).toMatchObject({ id: "q-1", name: "Đơn mới", sql: "SELECT * FROM orders" });
    expect(await screen.findByText("Đơn mới")).toBeInTheDocument();
  });

  it("deletes only after confirmation", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.title")));
    fireEvent.contextMenu(await screen.findByText("Đơn hàng"));
    await user.click(await screen.findByRole("menuitem", { name: t("saved.menu.delete") }));
    let dialog = await screen.findByRole("dialog", { name: t("saved.delete_title") });
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(deleted).toEqual([]);

    fireEvent.contextMenu(screen.getByText("Đơn hàng"));
    await user.click(await screen.findByRole("menuitem", { name: t("saved.menu.delete") }));
    dialog = await screen.findByRole("dialog", { name: t("saved.delete_title") });
    await user.click(within(dialog).getByRole("button", { name: t("common.delete") }));
    await waitFor(() => expect(deleted).toEqual(["q-1"]));
    await waitFor(() => expect(screen.queryByText("Đơn hàng")).toBeNull());
  });
});

describe("saved queries grouped by database", () => {
  const connOnly: SavedQuery_Serialize = { ...bound, id: "q-3", name: "Toàn kết nối", database: null, sql: "SELECT 3" };
  const orphan: SavedQuery_Serialize = { ...bound, id: "q-4", name: "Cũ", database: "old_db", sql: "SELECT 4" };

  function Grouped({ shown }: { shown: string[] | null }) {
    return (
      <div>
        <section aria-label="crm">
          <DatabaseSavedQueries connId="c1" db="crm" depth={1} />
        </section>
        <section aria-label="shop">
          <DatabaseSavedQueries connId="c1" db="shop" depth={1} />
        </section>
        <section aria-label="connection">
          <ConnectionSavedQueries connId="c1" depth={0} shownDatabases={shown} />
        </section>
        <section aria-label="unbound">
          <UnboundSavedQueries />
        </section>
      </div>
    );
  }
  const folder = (name: string) => within(screen.getByRole("region", { name }));

  it("database-bound queries sit under their database, the rest under the connection or unbound", async () => {
    queries = [bound, connOnly, orphan, free];
    const user = userEvent.setup();
    renderWithProviders(<Grouped shown={["crm", "shop"]} />);
    // crm: its query, with a count; shop has none (no folder).
    const crm = await screen.findByRole("region", { name: "crm" });
    await waitFor(() => expect(within(crm).getByText(t("saved.title"))).toBeInTheDocument());
    expect(within(crm).getByText("1")).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "shop" })).toBeEmptyDOMElement();
    await user.click(within(crm).getByText(t("saved.title")));
    expect(within(crm).getByText("Đơn hàng")).toBeInTheDocument();

    // The connection's folder: no database, or a database not listed (named on the row).
    await user.click(folder("connection").getByText(t("saved.title")));
    expect(folder("connection").getByText("Toàn kết nối")).toBeInTheDocument();
    expect(folder("connection").getByText("Cũ")).toBeInTheDocument();
    expect(folder("connection").getByText("old_db")).toBeInTheDocument();
    expect(folder("connection").queryByText("Đơn hàng")).toBeNull();

    await user.click(folder("unbound").getByText(t("saved.unbound")));
    expect(folder("unbound").getByText("Chung")).toBeInTheDocument();
  });

  it("while the databases are not shown (connection closed), every query of the connection stays reachable", async () => {
    queries = [bound, connOnly];
    const user = userEvent.setup();
    renderWithProviders(<Grouped shown={null} />);
    await user.click(await folder("connection").findByText(t("saved.title")));
    expect(folder("connection").getByText("Đơn hàng")).toBeInTheDocument();
    expect(folder("connection").getByText("Toàn kết nối")).toBeInTheDocument();
  });

  it("opening uses the query's connection and database, checked before use", async () => {
    queries = [bound, connOnly];
    const user = userEvent.setup();
    renderWithProviders(<Grouped shown={["crm"]} />);
    await user.click(await folder("crm").findByText(t("saved.title")));
    await user.dblClick(folder("crm").getByText("Đơn hàng"));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ connId: "c1", database: "crm", verifyDatabase: true, savedQueryId: "q-1" });
    // No database: the connection's default, nothing to check.
    await user.click(folder("connection").getByText(t("saved.title")));
    await user.dblClick(folder("connection").getByText("Toàn kết nối"));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ connId: "c1", database: "shop", savedQueryId: "q-3" });
    expect(useTabs.getState().tabs.at(-1)!.verifyDatabase).toBeUndefined();
  });

  it("a re-save keeps the stored database unless the tab is now on another one", () => {
    expect(resavedDatabase("crm", "crm", "shop")).toBe("crm");
    expect(resavedDatabase(null, "shop", "shop")).toBeNull();
    expect(resavedDatabase(null, "crm", "shop")).toBe("crm");
    expect(resavedDatabase("crm", "shop", "shop")).toBe("shop");
    expect(resavedDatabase("crm", null, "shop")).toBeNull();
    // Its database was missing on opening (the tab is on the default): kept, unless the tab moved on.
    expect(resavedDatabase("gone", "shop", "shop", "gone")).toBe("gone");
    expect(resavedDatabase("gone", "crm", "shop", "gone")).toBe("crm");
  });
});

describe("saved queries never open as SQL on a Redis or MongoDB connection", () => {
  const sql = { config: { id: "c1", kind: "MySql", name: "shop-dev", default_database: "shop" } };
  const redis = { config: { id: "r1", kind: "Redis", name: "cache", default_database: null } };
  const mongo = { config: { id: "m1", kind: "Mongo", name: "docs", default_database: "app" } };
  const target = { database: "app", collection: "orders" };
  const activeTab = {
    redis: { id: "rt", kind: "redis", title: "cache", connId: "r1", database: null, redisDb: 0 },
    mongo: { id: "mt", kind: "mongo_collection", title: "orders", connId: "m1", database: "app", target },
  } as const;

  function openAs(kind: "redis" | "mongo") {
    const tab = activeTab[kind];
    useTabs.setState({ tabs: [tab], activeId: tab.id });
    useSessions.setState({ active: tab.connId });
  }

  it.each(["redis", "mongo"] as const)("with a %s tab active, an unbound query opens on the SQL connection", async (kind) => {
    connections = [redis, mongo, sql];
    openAs(kind);
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.unbound")));
    await user.dblClick(await screen.findByText("Chung"));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ kind: "sql", connId: "c1", database: "shop", savedQueryId: "q-2" });
  });

  it("a query bound to a connection that is not SQL opens on a SQL one, on its default database", async () => {
    connections = [mongo, sql];
    queries = [{ ...bound, id: "q-5", name: "Lạc", connection_id: "m1", database: "app" }];
    openAs("mongo");
    const user = userEvent.setup();
    renderWithProviders(<ConnectionSavedQueries connId="m1" depth={0} />);
    await user.click(await screen.findByText(t("saved.title")));
    await user.dblClick(await screen.findByText("Lạc"));
    const tab = useTabs.getState().tabs.at(-1)!;
    expect(tab).toMatchObject({ kind: "sql", connId: "c1", database: "shop", savedQueryId: "q-5" });
    expect(tab.verifyDatabase).toBeUndefined();
  });

  it("with no SQL connection at all, opening is disabled and says why", async () => {
    connections = [redis, mongo];
    openAs("redis");
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.unbound")));
    const row = await screen.findByText("Chung");
    await user.dblClick(row);
    fireEvent.keyDown(row, { key: "Enter" });
    expect(useTabs.getState().tabs).toEqual([activeTab.redis]);
    expect(row.closest("[role=treeitem]")).toHaveAttribute("title", expect.stringContaining(t("saved.no_sql_connection")));
    fireEvent.contextMenu(row);
    const item = await screen.findByRole("menuitem", { name: t("saved.menu.open") });
    expect(item).toHaveAttribute("data-disabled");
    expect(item.parentElement).toHaveAttribute("title", t("saved.no_sql_connection"));
  });
});
