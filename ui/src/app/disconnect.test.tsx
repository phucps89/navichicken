import { QueryClient } from "@tanstack/react-query";
import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { EditorView } from "@codemirror/view";
import { StrictMode } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { useConnectionsUi } from "@/features/connections/connectionsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { useExplorerUi } from "@/features/explorer/explorerStore";
import { useProfileUi } from "@/features/profile/profileStore";
import { i18n } from "@/i18n";
import type {
  AppInfo,
  AppSettings_Serialize,
  ConnectionView_Serialize,
  DataSourceKind,
  ProfilesView_Serialize,
  TablePage_Serialize,
} from "@/ipc/bindings";
import { useUiStore } from "@/stores/ui";
import { App } from "./App";
import { openDdlTab, openMongoCollectionTab, openMongoQueryTab, openQueryTab, openRedisTab, openTableTab } from "./tabActions";
import { useTabs } from "./tabsStore";

/**
 * Disconnecting a connection with open tabs (closing it from the tree,
 * deleting it, losing it, switching profiles) must leave the app on screen:
 * the whole shell rendered, every tab showing a disconnected state. And a
 * render error must never blank the window: it stays in its tab, or the
 * shell shows a recoverable view.
 */

/** Parts made to fail on demand (error boundary tests). */
const crash = vi.hoisted(() => ({ statusBar: false }));

vi.mock("./StatusBar", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./StatusBar")>();
  const { createElement } = await import("react");
  return {
    StatusBar: () => {
      if (crash.statusBar) throw new Error("status bar failed");
      return createElement(actual.StatusBar);
    },
  };
});

/** A DDL tab of an object with this name fails to render. */
const EXPLODING = "exploding";

vi.mock("@/features/explorer/DdlViewer", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/explorer/DdlViewer")>();
  const { createElement } = await import("react");
  return {
    ...actual,
    DdlViewer: (props: Parameters<typeof actual.DdlViewer>[0]) => {
      if (props.tab.title === "exploding") throw new Error("ddl view failed");
      return createElement(actual.DdlViewer, props);
    },
  };
});

const t = i18n.getFixedT("en");

const info: AppInfo = {
  version: "0.1.0",
  os: "macos",
  drivers: [
    { kind: "MySql", display_name: "MySQL", default_port: 3306, paradigm: "sql", capabilities: ["query"] },
    { kind: "Redis", display_name: "Redis", default_port: 6379, paradigm: "key_value", capabilities: [] },
    { kind: "Mongo", display_name: "MongoDB", default_port: 27017, paradigm: "document", capabilities: [] },
  ],
};

function connection(id: string, name: string, kind: DataSourceKind): ConnectionView_Serialize {
  return {
    config: {
      id,
      name,
      kind,
      group_id: null,
      environment: "Dev",
      read_only: false,
      endpoint: { Tcp: { host: "db", port: 3306 } },
      auth: { username: "app", method: "Password" },
      default_database: kind === "MySql" ? "shop" : null,
      tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
      ssh: null,
      timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
      options: {},
    },
    secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
  };
}

const shop = connection("c1", "shop", "MySql");
const cache = connection("r1", "cache", "Redis");
const docs = connection("m1", "docs", "Mongo");

const usersTable = { database: "shop", schema: null, name: "users" };

function tablePage(): TablePage_Serialize {
  const col = (name: string) => ({
    name,
    db_type: "VARCHAR",
    nullable: true,
    is_primary_key: name === "id",
    source_table: usersTable,
    source_column: name,
  });
  return {
    result_id: "page-1",
    columns: [col("id"), col("name")],
    rows: [[{ t: "int", v: 1 }, { t: "text", v: "An" }]],
    keys: { primary: ["id"], unique_not_null: [] },
    key_columns: ["id"],
    has_more: false,
    read_only_reason: null,
  };
}

let settings: AppSettings_Serialize;
let profiles: ProfilesView_Serialize;
let connections: ConnectionView_Serialize[];
/** Connections the (mock) backend has open. */
let backendOpen: Set<string>;
let calls: string[];

const runOutcome = {
  kind: "completed",
  statements: [
    {
      index: 0,
      results: [
        {
          kind: "rows",
          result_id: "r1",
          columns: [{ name: "n", db_type: "INT", nullable: true, is_primary_key: false, source_table: null, source_column: null }],
          source_columns: [null],
          first_page: [[{ t: "int", v: 42 }]],
          total_buffered: 1,
          has_more: false,
          truncated: false,
          elapsed_ms: 1,
          editable_table: null,
          key_columns: [],
          read_only_reason: null,
          from_only: false,
        },
      ],
    },
  ],
  in_transaction: false,
  warnings: [],
};

const notOpen = (connId: string) => ({ code: "session.not_open", params: { id: connId }, detail: null });

/** Like the engine: a connection that is closed (by any command) is reported with a `connection-status` event. */
function reportClosed(connId: string) {
  if (!backendOpen.delete(connId)) return;
  void emit("connection-status", { conn_id: connId, status: { state: "closed" } });
}

function installIpc() {
  mockIPC((cmd, args) => {
    calls.push(cmd);
    const a = (args ?? {}) as Record<string, unknown>;
    const connId = a.connId as string | undefined;
    // Like the backend: commands on a closed connection fail with an error.
    if (connId !== undefined && cmd !== "open_connection" && cmd !== "close_connection" && !backendOpen.has(connId)) {
      throw notOpen(connId);
    }
    switch (cmd) {
      case "get_app_info":
        return info;
      case "get_app_settings":
        return settings;
      case "list_profiles":
        return profiles;
      case "open_profile": {
        // Like the backend: switching profiles closes every connection.
        const id = a.id as string;
        for (const connId of [...backendOpen]) reportClosed(connId);
        profiles = { ...profiles, active: id };
        connections = [];
        return profiles.profiles.find((p) => p.id === id);
      }
      case "list_connections":
        return connections;
      case "list_groups":
        return [];
      case "load_tabs":
        return [];
      case "save_tabs":
      case "close_editor_session":
      case "release_result":
      case "redis_close_console":
      case "plugin:window|set_title":
        return null;
      case "open_connection": {
        const id = a.id as string;
        backendOpen.add(id);
        return { conn_id: id, server: { product: "x", version: "1" }, via_tunnel: false, warnings: [] };
      }
      case "close_connection":
        reportClosed(a.id as string);
        return null;
      case "delete_connection":
        // The backend closes a deleted connection that is open (and reports it).
        connections = connections.filter((c) => c.config.id !== a.id);
        reportClosed(a.id as string);
        return null;
      case "open_editor_session":
        return "s1";
      case "session_state":
        return { in_transaction: false, manual_tx: false, database: null };
      case "list_databases":
        return ["shop"];
      case "list_schemas":
        return [];
      case "list_objects": {
        const scope = a.scope as { database: string; schema: string | null; kind: string };
        return scope.kind === "Table" ? [{ kind: "Table", database: scope.database, schema: null, name: "users", parent: null, signature: null }] : [];
      }
      case "object_ddl":
        return "CREATE TABLE users (id int)";
      case "run_script":
        return runOutcome;
      case "fetch_page":
        return [];
      case "completion_schema":
        return [];
      case "open_table_page":
        return tablePage();
      case "redis_overview":
        return { mode: "standalone", nodes: [{ id: "n1", addr: "cache:6379", primary: true }], databases: [{ index: 0, keys: 1 }], separator: ":" };
      case "redis_scan":
        return { keys: [{ key: { t: "utf8", v: "greeting" }, key_type: { t: "string" } }], cursor: null };
      case "redis_key_info":
        return { key: a.key, key_type: { t: "string" }, ttl_ms: null, length: 5, encoding: "raw", memory_bytes: 64 };
      case "redis_read_value":
        return { t: "string", v: { value: { bytes: { t: "utf8", v: "hello" }, len: 5 } } };
      case "redis_open_console":
        return "console1";
      case "redis_server_info":
      case "redis_client_list":
      case "redis_slowlog":
      case "search_history":
      case "mongo_list_indexes":
        return [];
      case "mongo_list_databases":
        return ["shop"];
      case "mongo_list_collections":
        return [{ name: "orders", kind: "collection" }];
      case "mongo_find":
        return {
          result_id: "mr1",
          page: { columns: ["_id"], rows: [], has_more: false },
          total_buffered: 0,
          truncated: false,
          elapsed_ms: 1,
          read_only_reason: null,
        };
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  }, { shouldMockEvents: true });
}

/** What was logged with `console.error` (React's render errors, the boundaries' logs). */
let reactErrors: unknown[][];
let consoleError: ReturnType<typeof vi.spyOn>;

beforeAll(() => {
  // The key browser is virtualised: it shows rows only in a measured height.
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(600);
});

beforeEach(async () => {
  settings = { language: "en", theme: "system", last_profile: "p1", profiles: [] };
  profiles = {
    profiles: [{ id: "p1", name: "Work", protection: "os_keychain", created_at: "2026-12-12T00:00:00Z" }],
    active: "p1",
    os_keychain_available: true,
  };
  connections = [shop, cache, docs];
  backendOpen = new Set();
  calls = [];
  reactErrors = [];
  crash.statusBar = false;
  useUiStore.setState({ settingsOpen: false, quickOpen: false, shortcutsOpen: false });
  useSessions.getState().reset();
  useProfileUi.setState({ dialog: null, openError: null });
  useConnectionsUi.setState({ filter: "", collapsed: {}, form: null, dialog: null });
  useExplorerUi.setState({ expanded: {} });
  useTabs.getState().restore(null, []);
  await i18n.changeLanguage("en");
  installIpc();
  // Collected (and checked), not printed.
  consoleError = vi.spyOn(console, "error").mockImplementation((...args: unknown[]) => {
    reactErrors.push(args);
  });
});

afterEach(() => {
  consoleError.mockRestore();
});

function renderApp() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(
    <StrictMode>
      <App queryClient={client} />
    </StrictMode>,
  );
}

/** The tree row of a connection (top level; its databases are rows too). */
const row = (name: string) =>
  waitFor(() => {
    const found = screen
      .getAllByRole("treeitem")
      .find((item) => item.getAttribute("aria-level") === "1" && within(item).queryByText(name) !== null);
    if (!found) throw new Error(`no connection row ${name}`);
    return found;
  });

/** Opens a connection as the user does: double-click on its row in the tree. */
async function openFromTree(name: string, connId: string) {
  fireEvent.doubleClick(await row(name));
  await waitFor(() => expect(useSessions.getState().open[connId]?.link).toBe("connected"));
}

/** Closes a connection as the user does: "Close connection" in its context menu. */
async function closeFromTree(name: string, connId: string) {
  fireEvent.contextMenu(await row(name));
  const menu = await screen.findByRole("menu");
  await userEvent.click(within(menu).getByRole("menuitem", { name: t("tree.menu.close") }));
  await waitFor(() => expect(useSessions.getState().open[connId]).toBeUndefined());
}

/** The shell is still on screen: toolbar, tree, tab area and status bar. */
async function expectShellRendered() {
  // Let effects, queries and microtasks of the disconnect settle.
  await act(async () => {
    await new Promise((r) => setTimeout(r, 50));
  });
  // Looked up in the DOM: a modal dialog (e.g. "connection lost") hides the
  // shell from the accessibility tree, not from the screen.
  const labelled = (role: string, label: string) => document.querySelector(`[role="${role}"][aria-label="${label}"]`);
  expect(labelled("toolbar", t("toolbar.label"))).toBeInTheDocument();
  expect(document.querySelector(`nav[aria-label="${t("tree.title")}"]`)).toBeInTheDocument();
  expect(document.querySelector(`main[aria-label="${t("tabs.title")}"]`)).toBeInTheDocument();
  expect(document.querySelector("footer")).toBeInTheDocument();
  // Nothing failed to render (no boundary caught anything either).
  expect(reactErrors).toEqual([]);
}

/** The panel of the active tab. */
function activePanel(): HTMLElement {
  const id = useTabs.getState().activeId;
  const panel = document.getElementById(`tabpanel-${id}`);
  if (!panel) throw new Error("no active tab panel");
  return panel;
}

/** Shows the first tab of `kind`. */
function show(kind: string) {
  act(() => {
    const tab = useTabs.getState().tabs.find((x) => x.kind === kind);
    if (tab) useTabs.getState().activate(tab.id);
  });
}

async function startApp() {
  renderApp();
  await row("shop");
  await waitFor(() => expect(useTabs.getState().profileId).toBe("p1"));
}

describe("disconnecting keeps the app rendered", () => {
  it("disconnect_keeps_app_rendered_sql_tabs", async () => {
    await startApp();
    await openFromTree("shop", "c1");
    // Expand the database and its tables; double-click a table opens its data.
    await userEvent.click(await screen.findByRole("treeitem", { name: "shop" }));
    await userEvent.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Table") }));
    await userEvent.dblClick(await screen.findByRole("treeitem", { name: "users" }));
    expect(await screen.findByRole("cell", { name: "An" })).toBeInTheDocument();
    fireEvent.contextMenu(screen.getByRole("treeitem", { name: "users" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: t("explorer.menu.view_ddl") }));
    act(() => {
      openQueryTab(t, "c1", "shop", "select 42");
    });
    const run = await screen.findByRole("button", { name: t("editor.run_all") });
    await waitFor(() => expect(run).toBeEnabled());
    await userEvent.click(run);
    expect(await screen.findByRole("cell", { name: "42" })).toBeInTheDocument();

    await closeFromTree("shop", "c1");
    await expectShellRendered();
    // The SQL tab offers to open the connection again.
    expect(screen.getByRole("button", { name: t("editor.open_connection") })).toBeInTheDocument();
  });

  it("disconnect_keeps_app_rendered_redis_and_mongo_tabs", async () => {
    await startApp();
    await openFromTree("cache", "r1");
    act(() => {
      openRedisTab(t, "r1", 0);
    });
    const views = await screen.findByRole("tablist", { name: t("redis.tab.views", { db: 0 }) });
    const scan = await screen.findByRole("button", { name: t("redis.keys.scan") });
    await waitFor(() => expect(scan).toBeEnabled());
    await userEvent.click(scan);
    await userEvent.click(await screen.findByRole("treeitem", { name: "greeting" }));
    expect(await screen.findByRole("heading", { name: "greeting" })).toBeInTheDocument();
    // Radix tabs switch on mousedown.
    fireEvent.mouseDown(within(views).getByRole("tab", { name: t("redis.tab.console") }), { button: 0 });
    expect(await screen.findByRole("textbox", { name: t("redis.console.input") })).toBeInTheDocument();
    fireEvent.mouseDown(within(views).getByRole("tab", { name: t("redis.tab.server") }), { button: 0 });
    await waitFor(() => expect(calls).toContain("redis_server_info"));
    fireEvent.mouseDown(within(views).getByRole("tab", { name: t("redis.tab.keys") }), { button: 0 });
    await openFromTree("docs", "m1");
    act(() => {
      openMongoCollectionTab("m1", { database: "shop", collection: "orders" });
    });
    await waitFor(() => expect(calls).toContain("mongo_find"));
    act(() => {
      openMongoQueryTab(t, "m1", { database: "shop", collection: "orders" });
    });

    await closeFromTree("docs", "m1");
    await expectShellRendered();
    // The Mongo tabs say the connection is closed; what needs it is disabled.
    for (const kind of ["mongo_query", "mongo_collection"]) {
      show(kind);
      const panel = within(activePanel());
      expect(panel.getByRole("status")).toHaveTextContent(t("tabs.disconnected.closed", { name: "docs" }));
      expect(panel.getByRole("button", { name: t("mongo.query.run") })).toBeDisabled();
    }
    expect(within(activePanel()).getByRole("button", { name: t("mongo.query.count") })).toBeDisabled();

    show("redis");
    await closeFromTree("cache", "r1");
    await expectShellRendered();
    const redis = within(activePanel());
    expect(redis.getByRole("status")).toHaveTextContent(t("tabs.disconnected.closed", { name: "cache" }));
    expect(redis.getByRole("button", { name: t("redis.keys.scan") })).toBeDisabled();
    // What was shown stays (the selected key).
    expect(redis.getByRole("heading", { name: "greeting" })).toBeInTheDocument();

    // "Open connection" opens it again: the controls are back.
    await userEvent.click(redis.getByRole("button", { name: t("editor.open_connection") }));
    await waitFor(() => expect(useSessions.getState().open.r1?.link).toBe("connected"));
    await waitFor(() => expect(redis.queryByRole("status")).toBeNull());
    expect(redis.getByRole("button", { name: t("redis.keys.scan") })).toBeEnabled();
    show("mongo_collection");
    const mongo = within(activePanel());
    await userEvent.click(mongo.getByRole("button", { name: t("editor.open_connection") }));
    await waitFor(() => expect(mongo.getByRole("button", { name: t("mongo.query.run") })).toBeEnabled());
    await expectShellRendered();
  });
});

describe("keyboard while disconnected", () => {
  /** Presses `key` (with ⌘/Ctrl when `mod`) in a CodeMirror field of the active tab. */
  const pressIn = (label: string, mod: boolean) => {
    const view = EditorView.findFromDOM(within(activePanel()).getByRole("textbox", { name: label }))!;
    act(() => {
      view.contentDOM.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", ctrlKey: mod, metaKey: mod, bubbles: true, cancelable: true }),
      );
    });
  };
  const RUNS = ["run_script", "open_table_page", "mongo_check_json", "mongo_find", "mongo_aggregate", "mongo_count", "redis_console_run", "redis_open_console"];
  /** Which of `cmds` run something on the connection. */
  const sent = (...cmds: string[]) => cmds.filter((c) => RUNS.includes(c));

  it("keyboard_runs_nothing_while_disconnected", async () => {
    await startApp();
    await openFromTree("shop", "c1");
    act(() => {
      openQueryTab(t, "c1", "shop", "select 42");
    });
    await waitFor(() => expect(within(activePanel()).getByRole("button", { name: t("editor.run_all") })).toBeEnabled());
    await openFromTree("docs", "m1");
    await openFromTree("cache", "r1");
    act(() => {
      openRedisTab(t, "r1", 0);
    });
    const views = await screen.findByRole("tablist", { name: t("redis.tab.views", { db: 0 }) });
    await waitFor(() => expect(within(activePanel()).getByRole("button", { name: t("redis.keys.scan") })).toBeEnabled());
    fireEvent.mouseDown(within(views).getByRole("tab", { name: t("redis.tab.console") }), { button: 0 });
    const consoleInput = await screen.findByRole("textbox", { name: t("redis.console.input") });
    await waitFor(() => expect(calls).toContain("redis_open_console"));
    fireEvent.change(consoleInput, { target: { value: "PING" } });
    expect(consoleInput).toHaveValue("PING");
    act(() => {
      openMongoCollectionTab("m1", { database: "shop", collection: "orders" });
      openMongoQueryTab(t, "m1", { database: "shop", collection: "orders" });
    });
    await waitFor(() => expect(calls).toContain("mongo_find"));

    await closeFromTree("shop", "c1");
    await closeFromTree("docs", "m1");
    await closeFromTree("cache", "r1");
    await expectShellRendered();
    const before = calls.length;

    // ⌘/Ctrl+Enter in the SQL editor.
    show("sql");
    const sql = activePanel().querySelector(".cm-content");
    if (!sql) throw new Error("no SQL editor");
    act(() => {
      sql.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, metaKey: true, bubbles: true, cancelable: true }));
    });

    // Enter and ⌘/Ctrl+Enter in a Mongo query bar field, in both kinds of tab.
    for (const kind of ["mongo_collection", "mongo_query"]) {
      show(kind);
      const filter = EditorView.findFromDOM(within(activePanel()).getByRole("textbox", { name: t("mongo.query.filter") }))!;
      act(() => filter.dispatch({ changes: { from: 0, to: filter.state.doc.length, insert: '{"status":"paid"}' } }));
      pressIn(t("mongo.query.filter"), false);
      pressIn(t("mongo.query.filter"), true);
      pressIn(t("mongo.query.sort"), true);
    }
    // Enter in the Redis console (its input is disabled; the key still reaches it).
    show("redis");
    fireEvent.keyDown(within(activePanel()).getByRole("textbox", { name: t("redis.console.input"), hidden: true }), { key: "Enter" });

    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    // Nothing was sent: no JSON check, find, aggregate, count or console line.
    expect(sent(...calls.slice(before))).toEqual([]);
    await expectShellRendered();
  });
});

/** Opens one tab of every kind on the three connections (each opened from the tree first). */
async function openEveryKindOfTab() {
  await openFromTree("shop", "c1");
  await openFromTree("cache", "r1");
  await openFromTree("docs", "m1");
  act(() => {
    openTableTab("c1", { kind: "Table", database: "shop", schema: null, name: "users", parent: null, signature: null });
    openDdlTab("c1", { kind: "Table", database: "shop", schema: null, name: "users", parent: null, signature: null });
    openRedisTab(t, "r1", 0);
    openMongoCollectionTab("m1", { database: "shop", collection: "orders" });
    openMongoQueryTab(t, "m1", { database: "shop", collection: "orders" });
    openQueryTab(t, "c1", "shop", "select 42");
  });
  await waitFor(() => expect(calls).toContain("mongo_find"));
}

/** Shows every tab in turn: each must render (none may take the app down). */
async function showEveryTab() {
  for (const tab of useTabs.getState().tabs) {
    act(() => useTabs.getState().activate(tab.id));
    await expectShellRendered();
  }
}

describe("other ways a connection goes away", () => {
  it("delete_connection_with_open_tabs_keeps_app_rendered", async () => {
    await startApp();
    await openEveryKindOfTab();
    for (const [name, connId] of [
      ["shop", "c1"],
      ["cache", "r1"],
      ["docs", "m1"],
    ] as const) {
      fireEvent.contextMenu(await row(name));
      await userEvent.click(await screen.findByRole("menuitem", { name: t("tree.menu.delete") }));
      const dialog = await screen.findByRole("dialog", { name: t("connections.delete_title") });
      await userEvent.click(within(dialog).getByRole("button", { name: t("common.delete") }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      // The deleted connection is closed too.
      await waitFor(() => expect(useSessions.getState().open[connId]).toBeUndefined());
      await expectShellRendered();
    }
    await showEveryTab();
    // Every tab says its connection is gone; none offers to open it.
    for (const kind of ["redis", "mongo_collection", "mongo_query", "ddl"]) {
      show(kind);
      expect(within(activePanel()).getByRole("status")).toHaveTextContent(t("tabs.disconnected.deleted"));
      expect(within(activePanel()).queryByRole("button", { name: t("editor.open_connection") })).toBeNull();
    }
    for (const kind of ["sql", "table"]) {
      show(kind);
      expect(activePanel()).toHaveTextContent(t("editor.connection_missing"));
    }
  });

  it("connection_lost_keeps_app_rendered", async () => {
    await startApp();
    await openEveryKindOfTab();
    for (const connId of ["c1", "r1", "m1"]) {
      backendOpen.delete(connId);
      act(() =>
        useSessions.getState().applyStatus({
          conn_id: connId,
          status: { state: "down", error: { code: "ssh.tunnel_down", params: {}, detail: null } },
        }),
      );
      await expectShellRendered();
      // The "connection lost" dialog is read and closed.
      expect(await screen.findByRole("dialog")).toBeInTheDocument();
      await userEvent.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    }
    await showEveryTab();
    // A lost connection must be opened again: every tab says so.
    for (const [kind, name] of [
      ["redis", "cache"],
      ["mongo_collection", "docs"],
      ["mongo_query", "docs"],
      ["ddl", "shop"],
    ] as const) {
      show(kind);
      expect(within(activePanel()).getByRole("status")).toHaveTextContent(t("tabs.disconnected.lost", { name }));
    }
    show("sql");
    expect(within(activePanel()).getByRole("button", { name: t("editor.open_connection") })).toBeInTheDocument();
    show("table");
    expect(within(activePanel()).getByText(t("table_data.connection_closed"))).toBeInTheDocument();
  });

  it("profile_lock_closes_all_without_blank", async () => {
    const other = { id: "p2", name: "Home", protection: "os_keychain" as const, created_at: "2026-12-12T00:00:00Z" };
    profiles = { ...profiles, profiles: [...profiles.profiles, other] };
    await startApp();
    await openEveryKindOfTab();
    screen.getByRole("button", { name: t("toolbar.profile", { name: "Work" }) }).focus();
    await userEvent.keyboard("{Enter}");
    await userEvent.click(await screen.findByRole("menuitemcheckbox", { name: "Home" }));
    await waitFor(() => expect(useTabs.getState().profileId).toBe("p2"));
    expect(useSessions.getState().open).toEqual({});
    await expectShellRendered();
  });
});

describe("error boundaries", () => {
  // jsdom reports an error thrown while rendering as uncaught (React rethrows
  // it in development) even when a boundary catches it: not printed here.
  const quiet = (e: ErrorEvent) => e.preventDefault();
  beforeEach(() => window.addEventListener("error", quiet));
  afterEach(() => window.removeEventListener("error", quiet));

  it("error_boundary_contains_a_throwing_tab", async () => {
    await startApp();
    await openFromTree("shop", "c1");
    act(() => {
      openQueryTab(t, "c1", "shop", "select 42");
      openDdlTab("c1", { kind: "Table", database: "shop", schema: null, name: EXPLODING, parent: null, signature: null });
    });
    // Only that tab shows the error, with what went wrong.
    const failed = within(activePanel());
    const alert = await failed.findByRole("alert");
    expect(alert).toHaveTextContent(t("crash.tab_title"));
    expect(alert).toHaveTextContent("ddl view failed");
    expect(screen.getByRole("navigation", { name: t("tree.title") })).toBeInTheDocument();
    expect(screen.getByRole("toolbar", { name: t("toolbar.label") })).toBeInTheDocument();
    // Logged without the error object (no settings or values): its message and where.
    const logged = reactErrors.flat().filter((a): a is string => typeof a === "string" && a.startsWith("[navichicken]"));
    expect(logged).toHaveLength(1);
    expect(logged[0]).toMatch(/^\[navichicken\] render error in tab: Error: ddl view failed/);
    expect(logged[0]).not.toContain("Password");

    // The other tab keeps working.
    show("sql");
    const run = within(activePanel()).getByRole("button", { name: t("editor.run_all") });
    await waitFor(() => expect(run).toBeEnabled());
    await userEvent.click(run);
    expect(await screen.findByRole("cell", { name: "42" })).toBeInTheDocument();

    // "Reload view" mounts it again (it fails again here); "Close tab" closes it.
    show("ddl");
    await userEvent.click(within(activePanel()).getByRole("button", { name: t("crash.reload_view") }));
    expect(await within(activePanel()).findByRole("alert")).toHaveTextContent(t("crash.tab_title"));
    await userEvent.click(within(activePanel()).getByRole("button", { name: t("crash.close_tab") }));
    await waitFor(() => expect(useTabs.getState().tabs.map((x) => x.kind)).toEqual(["sql"]));
    expect(within(activePanel()).getByRole("toolbar", { name: t("editor.toolbar") })).toBeInTheDocument();
  });

  it("error_boundary_top_level_shows_recoverable_view", async () => {
    crash.statusBar = true;
    renderApp();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(t("crash.app_title"));
    expect(alert).toHaveTextContent("status bar failed");
    expect(reactErrors.flat().some((a) => typeof a === "string" && a.startsWith("[navichicken] render error in app"))).toBe(true);

    // Once the cause is gone, "Reload app view" brings the shell back.
    crash.statusBar = false;
    await userEvent.click(within(alert).getByRole("button", { name: t("crash.reload_app") }));
    expect(await screen.findByRole("toolbar", { name: t("toolbar.label") })).toBeInTheDocument();
    expect(await row("shop")).toBeInTheDocument();
    expect(screen.queryByText(t("crash.app_title"))).toBeNull();
  });
});
