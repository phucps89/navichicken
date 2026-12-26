import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, Group_Serialize } from "@/ipc/bindings";
import { useExplorerUi } from "@/features/explorer/explorerStore";
import { renderWithProviders } from "@/test/render";
import { ConnectionTree } from "./ConnectionTree";
import { useConnectionsUi } from "./connectionsStore";
import { useSessions } from "./sessionStore";

const t = i18n.getFixedT("en");

const prod: Group_Serialize = { id: "g1", name: "Production", parent_id: null, sort: 0 };
const conn: ConnectionView_Serialize = {
  config: {
    id: "c1",
    name: "orders",
    kind: "Postgres",
    group_id: null,
    environment: "Staging",
    read_only: false,
    endpoint: { Tcp: { host: "db", port: 5432 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

let calls: { cmd: string; args: Record<string, unknown> }[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  useConnectionsUi.setState({ filter: "", collapsed: {}, form: null, dialog: null });
  useSessions.getState().reset();
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [conn];
      case "list_groups":
        return [prod];
      case "save_connection":
        return conn;
      case "open_connection":
        return { conn_id: "c1", server: { product: "PostgreSQL", version: "16.4" }, via_tunnel: false, warnings: [] };
      case "close_connection":
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

/** A minimal DataTransfer: jsdom has none. */
function dataTransfer() {
  const data = new Map<string, string>();
  return {
    get types() {
      return [...data.keys()];
    },
    setData: (k: string, v: string) => void data.set(k, v),
    getData: (k: string) => data.get(k) ?? "",
    dropEffect: "none",
    effectAllowed: "all",
  };
}

describe("ConnectionTree", () => {
  it.each([
    ["Postgres", "sql", ["ddl"], true],
    ["Postgres", "sql", [], false],
    ["Redis", "key_value", ["query"], false],
    ["Mongo", "document", ["query"], false],
  ] as const)("offers New database on an open %s (%s, %j) connection: %s", async (kind, paradigm, capabilities, offered) => {
    const view = { ...conn, config: { ...conn.config, kind } };
    mockIPC((cmd) => {
      if (cmd === "list_connections") return [view];
      if (cmd === "list_groups") return [];
      if (cmd === "list_profiles") return { profiles: [], active: "p1", os_keychain_available: true };
      if (cmd === "get_app_info") {
        return { version: "1", os: "macos", drivers: [{ kind, display_name: kind, default_port: 1, paradigm, capabilities }] };
      }
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    });
    useSessions.setState({ open: { c1: { link: "connected" } as never } });
    const { client } = renderWithProviders(<ConnectionTree />);
    fireEvent.contextMenu(await screen.findByRole("treeitem", { name: /orders/ }));
    await screen.findByRole("menu");
    await waitFor(() => expect(client.isFetching()).toBe(0));
    expect(screen.queryByRole("menuitem", { name: t("explorer.menu.new_database") }) !== null).toBe(offered);
  });

  it("dragging a connection onto a group moves it there and keeps its secrets", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    expect(within(row).getByText(t("env.staging"))).toHaveClass("bg-orange-500");
    const group = screen.getByText("Production");

    const dt = dataTransfer();
    fireEvent.dragStart(row, { dataTransfer: dt });
    fireEvent.dragOver(group, { dataTransfer: dt });
    fireEvent.drop(group, { dataTransfer: dt });

    await waitFor(() => expect(calls.some((c) => c.cmd === "save_connection")).toBe(true));
    const input = calls.find((c) => c.cmd === "save_connection")!.args.input as {
      config: { group_id: string | null };
      secrets: Record<string, unknown>;
    };
    expect(input.config.group_id).toBe("g1");
    expect(input.secrets).toEqual({});
  });

  it("the quick filter hides connections that do not match", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    await user.type(screen.getByLabelText(t("tree.filter_placeholder")), "nothing-like-this");
    expect(await screen.findByText(t("tree.no_match"))).toBeInTheDocument();
    expect(screen.queryByRole("treeitem", { name: /orders/ })).not.toBeInTheDocument();
  });

  it("the context menu edits a connection", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.contextMenu(row);
    await user.click(await screen.findByRole("menuitem", { name: t("tree.menu.edit") }));
    expect(useConnectionsUi.getState().form).toEqual({ mode: "edit", connection: conn });
    expect(screen.queryByRole("menuitem", { name: t("tree.menu.edit") })).not.toBeInTheDocument();
  });

  it("double-click opens the connection (not the edit form); on an open one it only expands", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.doubleClick(row);
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(useConnectionsUi.getState().form).toBeNull();
    expect(await within(row).findByRole("img", { name: t("tree.connected") })).toHaveClass("bg-green-500");
    // Opening expands it; collapsed again, a double-click expands it without reopening.
    await waitFor(() => expect(row).toHaveAttribute("aria-expanded", "true"));
    fireEvent.click(within(row).getByRole("button", { name: t("explorer.collapse") }));
    expect(row).toHaveAttribute("aria-expanded", "false");
    fireEvent.doubleClick(row);
    expect(row).toHaveAttribute("aria-expanded", "true");
    expect(calls.filter((c) => c.cmd === "open_connection")).toHaveLength(1);
    expect(useConnectionsUi.getState().form).toBeNull();
  });

  it("a connection row shows the database icon and a letter badge for its driver", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    expect(row.querySelector("svg[data-kind]")).toHaveAttribute("data-kind", "Database");
    const badge = row.querySelector("[data-driver]")!;
    expect(badge).toHaveAttribute("data-driver", "Postgres");
    expect(badge).toHaveAttribute("aria-hidden", "true");
    expect(badge).toHaveTextContent(t("tree.driver_short.Postgres"));
  });

  it("F5 on an open connection reads its databases again", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.doubleClick(row);
    const listed = () => calls.filter((c) => c.cmd === "list_databases").length;
    await waitFor(() => expect(listed()).toBe(1));
    fireEvent.keyDown(row, { key: "F5" });
    await waitFor(() => expect(listed()).toBe(2));
    fireEvent.keyDown(row, { key: "r", ctrlKey: true });
    await waitFor(() => expect(listed()).toBe(3));
  });

  it("double-click on a connection whose tunnel is down opens it again", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    act(() => {
      useSessions.getState().opened({ conn_id: "c1", server: { product: "PostgreSQL", version: "16.4" }, via_tunnel: true, warnings: [] });
      useSessions.getState().applyStatus({
        conn_id: "c1",
        status: { state: "down", error: { code: "ssh.timeout", params: {}, detail: null } },
      });
    });
    fireEvent.doubleClick(row);
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(useConnectionsUi.getState().form).toBeNull();
  });

  it("Open in the context menu opens the connection, then offers Close", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.contextMenu(row);
    await user.click(await screen.findByRole("menuitem", { name: t("tree.menu.open") }));
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(await within(row).findByRole("img", { name: t("tree.connected") })).toHaveClass("bg-green-500");
    expect(useSessions.getState().active).toBe("c1");

    fireEvent.contextMenu(row);
    await user.click(await screen.findByRole("menuitem", { name: t("tree.menu.close") }));
    await waitFor(() => expect(calls).toContainEqual({ cmd: "close_connection", args: { id: "c1" } }));
    await waitFor(() => expect(within(row).queryByRole("img", { name: t("tree.connected") })).not.toBeInTheDocument());
    expect(useSessions.getState().active).toBe(null);
  });

  it("a connection whose tunnel went down offers Open again", async () => {
    const user = userEvent.setup();
    useSessions
      .getState()
      .opened({ conn_id: "c1", server: { product: "PostgreSQL", version: "16" }, via_tunnel: true, warnings: [] });
    useSessions.getState().applyStatus({
      conn_id: "c1",
      status: { state: "down", error: { code: "ssh.connect_failed", params: {}, detail: null } },
    });
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    expect(within(row).getByRole("img", { name: t("status.down") })).toHaveClass("bg-destructive");
    fireEvent.contextMenu(row);
    expect(await screen.findByRole("menuitem", { name: t("tree.menu.close") })).toBeInTheDocument();
    await user.click(screen.getByRole("menuitem", { name: t("tree.menu.reopen") }));
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(await within(row).findByRole("img", { name: t("tree.connected") })).toBeInTheDocument();
  });
});

describe("explorer per paradigm", () => {
  const cache: ConnectionView_Serialize = {
    ...conn,
    config: { ...conn.config, id: "r1", name: "cache", kind: "Redis", endpoint: { Tcp: { host: "cache", port: 6379 } } },
  };
  const docs: ConnectionView_Serialize = {
    ...conn,
    config: { ...conn.config, id: "m1", name: "docs", kind: "Mongo", endpoint: { Tcp: { host: "docs", port: 27017 } } },
  };

  beforeEach(() => {
    mockIPC((cmd, args) => {
      calls.push({ cmd, args: args as Record<string, unknown> });
      switch (cmd) {
        case "list_profiles":
          return { profiles: [], active: "p1", os_keychain_available: true };
        case "get_app_info":
          return {
            version: "0.2.0",
            os: "macos",
            drivers: [
              { kind: "Postgres", display_name: "PostgreSQL", default_port: 5432, paradigm: "sql", capabilities: [] },
              { kind: "Redis", display_name: "Redis", default_port: 6379, paradigm: "key_value", capabilities: [] },
              { kind: "Mongo", display_name: "MongoDB", default_port: 27017, paradigm: "document", capabilities: [] },
            ],
          };
        case "list_connections":
          return [conn, cache, docs];
        case "list_groups":
          return [];
        case "list_databases":
          return ["pg_shop"];
        case "redis_overview":
          return { mode: "standalone", nodes: [], databases: [{ index: 0, keys: 3 }], separator: ":" };
        case "mongo_list_databases":
          return ["mongo_shop"];
        default:
          throw { code: "test.unknown_command", params: {}, detail: cmd };
      }
    });
    for (const id of ["c1", "r1", "m1"]) {
      useSessions.getState().opened({ conn_id: id, server: { product: "x", version: "1" }, via_tunnel: false, warnings: [] });
    }
    useExplorerUi.setState({ expanded: { c1: true, r1: true, m1: true } });
  });

  it("ConnectionTree_picks_tree_by_paradigm", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    const objectsOf = (name: string) => screen.findByRole("group", { name: t("explorer.objects_of", { name }) });
    // SQL: databases from the SQL explorer.
    expect(await within(await objectsOf("orders")).findByRole("treeitem", { name: "pg_shop" })).toBeInTheDocument();
    // Key-value: Redis databases with their key counts.
    expect(await within(await objectsOf("cache")).findByRole("treeitem", { name: "db0 (3)" })).toBeInTheDocument();
    // Document: MongoDB databases.
    expect(await within(await objectsOf("docs")).findByRole("treeitem", { name: "mongo_shop" })).toBeInTheDocument();

    // Each tree reads with its own commands only.
    const argsOf = (cmd: string) => calls.filter((c) => c.cmd === cmd).map((c) => c.args.connId);
    expect(argsOf("list_databases")).toEqual(["c1"]);
    expect(argsOf("redis_overview")).toEqual(["r1"]);
    expect(argsOf("mongo_list_databases")).toEqual(["m1"]);

    // A SQL "New query" is offered on SQL connections only.
    const row = (name: string) =>
      screen.getAllByRole("treeitem").find((el) => el.hasAttribute("draggable") && el.textContent?.includes(name))!;
    fireEvent.contextMenu(row("orders"));
    expect(await screen.findByRole("menuitem", { name: t("explorer.menu.new_query") })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    for (const name of ["cache", "docs"]) {
      fireEvent.contextMenu(row(name));
      await screen.findByRole("menuitem", { name: t("tree.menu.edit") });
      expect(screen.queryByRole("menuitem", { name: t("explorer.menu.new_query") })).not.toBeInTheDocument();
      await user.keyboard("{Escape}");
    }
  });
});

describe("the quick filter", () => {
  const khach: ConnectionView_Serialize = {
    ...conn,
    config: { ...conn.config, id: "c2", name: "Khách hàng VN", kind: "MySql", group_id: "g1" },
  };
  const filterBox = () => screen.getByLabelText(t("tree.filter_placeholder"));
  /** The row of a connection (a group's treeitem names its children too). */
  const connectionRow = (name: string) =>
    screen.queryAllByRole("treeitem").find((el) => el.hasAttribute("draggable") && el.textContent?.includes(name)) ?? null;
  const completionCalls = () => calls.filter((c) => c.cmd === "completion_schema");

  beforeEach(() => {
    useExplorerUi.setState({ expanded: {} });
    mockIPC((cmd, args) => {
      const a = args as Record<string, unknown>;
      calls.push({ cmd, args: a });
      switch (cmd) {
        case "list_profiles":
          return { profiles: [], active: "p1", os_keychain_available: true };
        case "list_connections":
          return [conn, khach];
        case "list_groups":
          return [prod];
        case "list_databases":
          return ["shop", "analytics", "information_schema"];
        case "completion_schema":
          return a.db === "shop"
            ? [{ schema: "public", name: "customers", columns: ["id"] }, { schema: "public", name: "orders_2024", columns: [] }]
            : a.db === "analytics"
              ? [{ schema: "public", name: "events", columns: [] }]
              : [];
        default:
          throw { code: "test.unknown_command", params: {}, detail: cmd };
      }
    });
  });

  it("matches connection names; the groups leading to them are expanded", async () => {
    const user = userEvent.setup();
    useConnectionsUi.setState({ collapsed: { g1: true } });
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    expect(connectionRow("Khách hàng VN")).toBeNull();

    await user.type(filterBox(), "Khách");
    await waitFor(() => expect(connectionRow("Khách hàng VN")).not.toBeNull());
    expect(screen.getAllByRole("treeitem").find((el) => el.textContent?.startsWith("Production"))).toHaveAttribute("aria-expanded", "true");
    await waitFor(() => expect(connectionRow("orders")).toBeNull());

    // Clearing the filter restores the expansion the user had.
    await user.clear(filterBox());
    await waitFor(() => expect(connectionRow("orders")).not.toBeNull());
    expect(screen.getAllByRole("treeitem").find((el) => el.textContent?.startsWith("Production"))).toHaveAttribute("aria-expanded", "false");
    expect(connectionRow("Khách hàng VN")).toBeNull();
  });

  it("ignores case and Vietnamese diacritics", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    await user.type(filterBox(), "KHACH HANG");
    await waitFor(() => expect(connectionRow("Khách hàng VN")).not.toBeNull());
    await waitFor(() => expect(connectionRow("orders")).toBeNull());
  });

  it("finds tables of an open connection from the completion schema, with their database expanded", async () => {
    const user = userEvent.setup();
    act(() => {
      useSessions.getState().opened({ conn_id: "c1", server: { product: "PostgreSQL", version: "16.4" }, via_tunnel: false, warnings: [] });
    });
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    // Nothing is read until the user filters.
    expect(completionCalls()).toEqual([]);

    await user.type(filterBox(), "custom");
    const table = await screen.findByRole("treeitem", { name: "customers" });
    expect(table).toBeInTheDocument();
    expect(screen.getByRole("treeitem", { name: "shop" })).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("treeitem", { name: "public" })).toHaveAttribute("aria-expanded", "true");
    expect(connectionRow("orders")).toHaveAttribute("aria-expanded", "true");
    expect(screen.queryByRole("treeitem", { name: "events" })).not.toBeInTheDocument();
    expect(screen.queryByRole("treeitem", { name: "analytics" })).not.toBeInTheDocument();
    expect(connectionRow("Khách hàng VN")).toBeNull();
    // One read per user database, once (not per keystroke; system databases skipped).
    expect(completionCalls().map((c) => c.args.db).sort()).toEqual(["analytics", "shop"]);
    await user.type(filterBox(), "ers");
    expect(await screen.findByRole("treeitem", { name: "customers" })).toBeInTheDocument();
    expect(completionCalls()).toHaveLength(2);

    // A database name matches too.
    await user.clear(filterBox());
    await user.type(filterBox(), "analyt");
    expect(await screen.findByRole("treeitem", { name: "analytics" })).toBeInTheDocument();
    expect(screen.queryByRole("treeitem", { name: "customers" })).not.toBeInTheDocument();

    // The explorer's own expansion is untouched once the filter is cleared.
    await user.clear(filterBox());
    await waitFor(() => expect(screen.queryByRole("treeitem", { name: "analytics" })).not.toBeInTheDocument());
    expect(useExplorerUi.getState().expanded).toEqual({});
  });

  it("says so when nothing matches", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    await user.type(filterBox(), "zzz-nothing");
    expect(await screen.findByText(t("tree.no_match"))).toBeInTheDocument();
    expect(connectionRow("orders")).toBeNull();
  });
});

describe("the quick filter on large schemas", () => {
  const filterBox = () => screen.getByLabelText(t("tree.filter_placeholder"));
  const tableRows = () => screen.queryAllByRole("treeitem").filter((el) => el.textContent?.startsWith("tbl_"));

  function mockLarge(databases: string[]) {
    mockIPC((cmd, args) => {
      const a = args as Record<string, unknown>;
      calls.push({ cmd, args: a });
      switch (cmd) {
        case "list_profiles":
          return { profiles: [], active: "p1", os_keychain_available: true };
        case "list_connections":
          return [conn];
        case "list_groups":
          return [];
        case "list_databases":
          return databases;
        case "completion_schema":
          return a.db === "shop" ? Array.from({ length: 5000 }, (_, i) => ({ schema: null, name: `tbl_${i}`, columns: [] })) : [];
        default:
          throw { code: "test.unknown_command", params: {}, detail: cmd };
      }
    });
    act(() => {
      useSessions.getState().opened({ conn_id: "c1", server: { product: "PostgreSQL", version: "16.4" }, via_tunnel: false, warnings: [] });
    });
  }

  it("shows at most 200 matches per database, then counts the rest", async () => {
    mockLarge(["shop"]);
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    // One character: connections only, no object search.
    await user.type(filterBox(), "t");
    await waitFor(() => expect(screen.queryByText(t("tree.no_match"))).toBeInTheDocument());
    expect(tableRows()).toHaveLength(0);
    expect(calls.filter((c) => c.cmd === "completion_schema")).toHaveLength(0);

    await user.type(filterBox(), "bl");
    expect(await screen.findByText(t("explorer.filter_more", { count: 4800 }))).toBeInTheDocument();
    expect(tableRows()).toHaveLength(200);
    expect(screen.queryByText(t("explorer.filter_capped", { max: 20 }))).not.toBeInTheDocument();
  });

  it("says when only the first 20 databases are searched", async () => {
    mockLarge(["shop", ...Array.from({ length: 24 }, (_, i) => `db_${i}`)]);
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    await user.type(filterBox(), "tbl_42");
    expect(await screen.findByText(t("explorer.filter_capped", { max: 20 }))).toBeInTheDocument();
    expect(calls.filter((c) => c.cmd === "completion_schema")).toHaveLength(20);
  });
});
