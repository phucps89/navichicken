import { mockIPC } from "@tauri-apps/api/mocks";
import { fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, ObjectScope_Deserialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { useExplorerUi } from "./explorerStore";
import { ObjectTree } from "./ObjectTree";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { designState } from "@/features/table-design/designTabState.fixtures";
import { useSchemaDialogs } from "./schemaActions";
import { templateFor } from "@/features/object-editor/objectTemplates";

const t = i18n.getFixedT("en");

function connection(kind: "MySql" | "Postgres"): ConnectionView_Serialize {
  return {
    config: {
      id: "c1",
      name: "shop-dev",
      kind,
      group_id: null,
      environment: "Dev",
      read_only: false,
      endpoint: { Tcp: { host: "db", port: 3306 } },
      auth: { username: "app", method: "Password" },
      default_database: null,
      tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
      ssh: null,
      timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
      options: {},
    },
    secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
  };
}

let calls: { cmd: string; args: Record<string, unknown> }[];
let capabilities: string[];
let outcomes: unknown[];

const done = (failure: unknown = null) => ({ kind: "done", value: { executed: failure ? 0 : 1, total: 1, applied: [], failure } });

async function openMenu(name: string | RegExp) {
  fireEvent.contextMenu(await screen.findByRole("treeitem", { name }));
  await screen.findByRole("menu");
}
const item = (key: string, name?: string) => screen.queryByRole("menuitem", { name: t(key, { name }) });

async function openTables(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole("treeitem", { name: "shop" }));
  await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Table") }));
  await screen.findByRole("treeitem", { name: "users" });
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  capabilities = ["query", "ddl"];
  outcomes = [];
  useSchemaDialogs.setState({ dialog: null });
  useGatedDialogs.setState({ queue: [] });
  useExplorerUi.setState({ expanded: {} });
  useTabs.getState().restore("p1", []);
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    const scope = (args as { scope?: ObjectScope_Deserialize }).scope;
    switch (cmd) {
      case "get_app_info":
        return {
          version: "1",
          os: "macos",
          drivers: ["MySql", "Postgres"].map((kind) => ({ kind, display_name: kind, default_port: 1, paradigm: "sql", capabilities })),
        };
      case "load_table_model":
      case "new_table_design": {
        const { database } = args as { database?: string };
        const loaded = { table: designState.draft, fingerprint: "f1", capabilities: designState.capabilities };
        if (cmd === "load_table_model") return loaded;
        return { ...loaded, table: { ...designState.draft, table: { database, schema: null, name: "" } } };
      }
      case "object_edit_source":
        return { text: "CREATE VIEW v AS SELECT 1", fingerprint: "f1" };
      case "drop_object":
      case "drop_database":
        return outcomes.shift() ?? done();
      case "list_databases":
        return ["shop"];
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_saved_queries":
        return [
          { id: "q1", name: "Top khách hàng", connection_id: "c1", database: "shop", sql: "SELECT 1", updated_at: "2026-12-12T10:00:00Z" },
          { id: "q2", name: "Elsewhere", connection_id: "c1", database: "crm", sql: "SELECT 2", updated_at: "2026-12-12T10:00:00Z" },
        ];
      case "list_schemas":
        return ["public"];
      case "list_objects":
        if (scope?.kind === "Function") {
          return ["integer", "text"].map((signature) => ({ kind: "Function", database: scope.database, schema: "public", name: "f", parent: null, signature }));
        }
        if (scope?.kind === "View") return [{ kind: "View", database: scope.database, schema: scope.schema ?? null, name: "v", parent: null, signature: null }];
        if (scope?.kind !== "Table") return [];
        return [{ kind: "Table", database: scope.database, schema: scope.schema ?? null, name: "users", parent: null, signature: null }];
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("ObjectTree", () => {
  it("loads each level when it is expanded and opens objects", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    // MySQL: object kinds straight under the database; nothing listed before a kind is expanded.
    await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Table") }));
    expect(calls.filter((c) => c.cmd === "list_objects")).toHaveLength(1);
    expect(await screen.findByRole("treeitem", { name: t("explorer.kind_count", { kind: t("explorer.kind.Table"), count: 1 }) })).toBeInTheDocument();
    expect(calls.find((c) => c.cmd === "list_objects")!.args.scope).toEqual({ database: "shop", schema: null, kind: "Table" });

    // Double-click opens the table's data tab.
    const users = screen.getByRole("treeitem", { name: "users" });
    await user.dblClick(users);
    expect(useTabs.getState().tabs).toEqual([
      expect.objectContaining({ kind: "table", connId: "c1", table: { database: "shop", schema: null, name: "users" } }),
    ]);

    // Context menu: view DDL, new query in this database.
    fireEvent.contextMenu(users);
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.view_ddl") }));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ kind: "ddl", object: { kind: "Table", name: "users" } });
    fireEvent.contextMenu(users);
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.new_query") }));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ kind: "sql", connId: "c1", database: "shop" });
  });

  it("lists Postgres schemas between databases and object kinds", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("Postgres")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    await user.click(await screen.findByRole("treeitem", { name: "public" }));
    await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Table") }));
    await waitFor(() =>
      expect(calls.find((c) => c.cmd === "list_objects")?.args.scope).toEqual({
        database: "shop",
        schema: "public",
        kind: "Table",
      }),
    );
    expect(await screen.findByRole("treeitem", { name: "users" })).toBeInTheDocument();
    expect(screen.getByRole("treeitem", { name: t("explorer.kind.Sequence") })).toBeInTheDocument();
  });

  it("lists each Postgres overload with its arguments and opens its own DDL", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("Postgres")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    await user.click(await screen.findByRole("treeitem", { name: "public" }));
    await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Function") }));
    const ints = await screen.findByRole("treeitem", { name: "f (integer)" });
    const texts = screen.getByRole("treeitem", { name: "f (text)" });
    await user.dblClick(ints);
    await user.dblClick(texts);
    expect(useTabs.getState().tabs).toEqual([
      expect.objectContaining({ kind: "ddl", title: "f(integer)", object: expect.objectContaining({ signature: "integer" }) }),
      expect.objectContaining({ kind: "ddl", title: "f(text)", object: expect.objectContaining({ signature: "text" }) }),
    ]);
  });

  it("F5 / Ctrl+R refresh the focused node's children, Enter opens a table's data", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    const db = await screen.findByRole("treeitem", { name: "shop" });
    await user.click(db);
    const tables = await screen.findByRole("treeitem", { name: t("explorer.kind.Table") });
    await user.click(tables);
    const users = await screen.findByRole("treeitem", { name: "users" });
    const listed = () => calls.filter((c) => c.cmd === "list_objects").length;
    expect(listed()).toBe(1);

    fireEvent.keyDown(screen.getByRole("treeitem", { name: /Tables/ }), { key: "F5" });
    await waitFor(() => expect(listed()).toBe(2));
    // On an object: its kind's list is read again.
    fireEvent.keyDown(users, { key: "r", ctrlKey: true });
    await waitFor(() => expect(listed()).toBe(3));
    // On the database: everything under it.
    fireEvent.keyDown(db, { key: "F5" });
    await waitFor(() => expect(listed()).toBe(4));

    fireEvent.keyDown(screen.getByRole("treeitem", { name: "users" }), { key: "Enter" });
    expect(useTabs.getState().tabs).toEqual([
      expect.objectContaining({ kind: "table", connId: "c1", table: { database: "shop", schema: null, name: "users" } }),
    ]);
  });

  it("shows each kind's icon on group and object rows", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("Postgres")} depth={1} />);
    const iconOf = (row: HTMLElement) => row.querySelector("svg[data-kind]")?.getAttribute("data-kind");
    const db = await screen.findByRole("treeitem", { name: "shop" });
    expect(iconOf(db)).toBe("Database");
    await user.click(db);
    const schema = await screen.findByRole("treeitem", { name: "public" });
    expect(iconOf(schema)).toBe("Schema");
    await user.click(schema);
    for (const kind of ["Table", "View", "Sequence", "Function", "Procedure", "Trigger"] as const) {
      expect(iconOf(screen.getByRole("treeitem", { name: t(`explorer.kind.${kind}`) })), kind).toBe(kind);
    }
    await user.click(screen.getByRole("treeitem", { name: t("explorer.kind.Table") }));
    expect(iconOf(await screen.findByRole("treeitem", { name: "users" }))).toBe("Table");
  });

  it("a database node lists the connection's saved queries on that database", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    const savedFolder = await screen.findByText(t("saved.title"));
    await user.click(savedFolder);
    expect(await screen.findByText("Top khách hàng")).toBeInTheDocument();
    expect(screen.queryByText("Elsewhere")).toBeNull();
  });
});

describe("ObjectTree DDL menus", () => {
  const confirm = {
    kind: "needs_confirmation",
    token: "tk",
    items: [{ statement_index: 0, sql_preview: "DROP TABLE `shop`.`users`", type_name: null, reason: { kind: "prod_write" }, ddl: null }],
  };

  it("ObjectTree_table_menu_has_design_rename_drop", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await openTables(user);
    await openMenu("users");
    for (const key of ["design_table", "rename_table", "drop_table"]) {
      await waitFor(() => expect(item(`explorer.menu.${key}`)).toBeInTheDocument());
    }
    await user.keyboard("{Escape}");
    await openMenu("shop");
    for (const key of ["new_table", "edit_database", "drop_database"]) expect(item(`explorer.menu.${key}`)).toBeInTheDocument();
    expect(item("explorer.menu.new_schema")).not.toBeInTheDocument();
    await user.keyboard("{Escape}");
    await openMenu(new RegExp(t("explorer.kind.Table")));
    expect(item("explorer.menu.new_table")).toBeInTheDocument();
  });

  it("offers schema operations on Postgres and drops one function overload by signature", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("Postgres")} depth={1} />);
    await openMenu("shop");
    await waitFor(() => expect(item("explorer.menu.new_schema")).toBeInTheDocument());
    expect(item("explorer.menu.drop_database")).toBeInTheDocument();
    expect(item("explorer.menu.edit_database")).not.toBeInTheDocument();
    expect(item("explorer.menu.new_table")).not.toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("treeitem", { name: "shop" }));
    await openMenu("public");
    expect(item("explorer.menu.new_table")).toBeInTheDocument();
    expect(item("explorer.menu.drop_schema")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("treeitem", { name: "public" }));
    await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Function") }));
    await openMenu("f (text)");
    await user.click(item("explorer.menu.drop_routine", "f(text)")!);
    await waitFor(() => expect(calls.find((c) => c.cmd === "drop_object")?.args.object).toMatchObject({ name: "f", signature: "text" }));
  });

  it("ObjectTree_hides_ddl_menus_without_capability", async () => {
    capabilities = ["query"];
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await openTables(user);
    await waitFor(() => expect(calls.some((c) => c.cmd === "get_app_info")).toBe(true));
    for (const name of ["users", "shop"]) {
      await openMenu(name);
      for (const key of ["design_table", "rename_table", "drop_table", "new_table", "edit_database", "drop_database"]) {
        expect(item(`explorer.menu.${key}`)).not.toBeInTheDocument();
      }
      await user.keyboard("{Escape}");
    }
  });

  it("drop_table_marks_design_tab_stale_and_refreshes_tree", async () => {
    outcomes = [confirm, done()];
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <ObjectTree connection={connection("MySql")} depth={1} />
        <GatedCallHost />
      </>,
    );
    await openTables(user);
    const id = useTabs.getState().open({ kind: "table_design", title: "Design: users", connId: "c1", design: designState });
    const listed = () => calls.filter((c) => c.cmd === "list_objects").length;
    const before = listed();
    await openMenu("users");
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.drop_table") }));
    await user.click(await screen.findByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(useTabs.getState().tabs.find((x) => x.id === id)?.designStale).toBe("dropped"));
    expect(calls.filter((c) => c.cmd === "drop_object").map((c) => c.args.confirmToken)).toEqual([null, "tk"]);
    expect(calls.find((c) => c.cmd === "drop_object")?.args.object).toMatchObject({ kind: "Table", database: "shop", schema: null, name: "users" });
    await waitFor(() => expect(listed()).toBeGreaterThan(before));
  });

  it("a refused drop says why and leaves the design tab alone", async () => {
    outcomes = [done({ statement_index: 0, retry_with_lock: false, error: { code: "ddl.system_object", params: { name: "shop" }, detail: null } })];
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await openTables(user);
    const id = useTabs.getState().open({ kind: "table_design", title: "d", connId: "c1", design: designState });
    await openMenu("users");
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.drop_table") }));
    await waitFor(() =>
      expect(useSchemaDialogs.getState().dialog).toMatchObject({ kind: "error", error: { error: { code: "ddl.system_object" } } }),
    );
    expect(useTabs.getState().tabs.find((x) => x.id === id)?.designStale).toBeUndefined();
  });

  it("Design table and New table open the designer on the right table", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await openTables(user);
    await openMenu("users");
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.design_table") }));
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(1));
    expect(calls.find((c) => c.cmd === "load_table_model")?.args.table).toEqual({ database: "shop", schema: null, name: "users" });
    expect(useTabs.getState().tabs[0]).toMatchObject({
      kind: "table_design",
      connId: "c1",
      title: t("table_design.tab_title", { name: "users" }),
      design: { isNew: false, original: designState.original, draft: designState.draft, fingerprint: "f1", applied: [] },
    });

    await openMenu(new RegExp(t("explorer.kind.Table")));
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.new_table") }));
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(2));
    expect(calls.find((c) => c.cmd === "new_table_design")?.args).toMatchObject({ database: "shop", schema: null });
    expect(useTabs.getState().tabs[1]).toMatchObject({
      kind: "table_design",
      title: t("table_design.new_tab_title"),
      design: { isNew: true, original: null, table: { database: "shop", schema: null, name: "" } },
    });
  });

  it("a read-only connection shows the items and the gate blocks them", async () => {
    outcomes = [{ kind: "blocked", code: "safety.read_only_blocked" }];
    const view = connection("MySql");
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <ObjectTree connection={{ ...view, config: { ...view.config, read_only: true } }} depth={1} />
        <GatedCallHost />
      </>,
    );
    await openTables(user);
    const id = useTabs.getState().open({ kind: "table_design", title: "d", connId: "c1", design: designState });
    await openMenu("users");
    await waitFor(() => expect(item("explorer.menu.drop_table")).toBeInTheDocument());
    for (const key of ["design_table", "rename_table"]) expect(item(`explorer.menu.${key}`)).toBeInTheDocument();
    await user.click(item("explorer.menu.drop_table")!);
    expect(await screen.findByRole("alertdialog")).toHaveTextContent(t("errors.safety.read_only_blocked"));
    expect(useTabs.getState().tabs.find((x) => x.id === id)?.designStale).toBeUndefined();
  });

  it("ObjectTree_group_new_opens_template_tab", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("Postgres")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    await user.click(await screen.findByRole("treeitem", { name: "public" }));
    await openMenu(t("explorer.kind.Procedure"));
    await waitFor(() => expect(item("explorer.menu.new_object")).toBeInTheDocument());
    await user.click(item("explorer.menu.new_object")!);
    expect(useTabs.getState().tabs[0]).toMatchObject({
      kind: "object_edit",
      database: "shop",
      objectEdit: {
        mode: "new",
        edit: {
          original: null,
          kind: "Procedure",
          database: "shop",
          schema: "public",
          text: templateFor("Postgres", "Procedure", { database: "shop", schema: "public" }),
          original_fingerprint: null,
        },
      },
    });
    await openMenu(t("explorer.kind.Sequence"));
    expect(item("explorer.menu.new_object")).not.toBeInTheDocument();
  });

  it("ObjectTree_pg_overloads_show_signature", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("Postgres")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    await user.click(await screen.findByRole("treeitem", { name: "public" }));
    await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.Function") }));
    expect(await screen.findByRole("treeitem", { name: "f (integer)" })).toBeInTheDocument();
    await openMenu("f (text)");
    await user.click(item("explorer.menu.edit_object")!);
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(1));
    const object = { kind: "Function", database: "shop", schema: "public", name: "f", parent: null, signature: "text" };
    expect(calls.find((c) => c.cmd === "object_edit_source")?.args.object).toEqual(object);
    expect(useTabs.getState().tabs[0]!.objectEdit).toEqual({
      mode: "edit",
      edit: { original: object, kind: "Function", database: "shop", schema: "public", text: "CREATE VIEW v AS SELECT 1", original_fingerprint: "f1" },
      loaded: "CREATE VIEW v AS SELECT 1",
    });
  });

  it("drops a view from its node and marks its open editor", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await user.click(await screen.findByRole("treeitem", { name: "shop" }));
    await user.click(await screen.findByRole("treeitem", { name: t("explorer.kind.View") }));
    await openMenu("v");
    await user.click(item("explorer.menu.edit_object")!);
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(1));
    await openMenu("v");
    await user.click(item("explorer.menu.drop_routine", "v")!);
    await waitFor(() => expect(useTabs.getState().tabs[0]!.designStale).toBe("dropped"));
  });

  it("marks the editor of a dropped table's trigger", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ObjectTree connection={connection("MySql")} depth={1} />);
    await openTables(user);
    const original = { kind: "Trigger" as const, database: "shop", schema: null, name: "tg", parent: "users", signature: null };
    const id = useTabs.getState().open({
      kind: "object_edit",
      title: "tg",
      connId: "c1",
      objectEdit: { mode: "edit", edit: { original, kind: "Trigger", database: "shop", schema: null, text: "x", original_fingerprint: null } },
    });
    await openMenu("users");
    await user.click(item("explorer.menu.drop_table")!);
    await waitFor(() => expect(useTabs.getState().tabs.find((x) => x.id === id)!.designStale).toBe("dropped"));
  });
});
