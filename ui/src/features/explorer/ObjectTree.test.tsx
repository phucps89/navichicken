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

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  useExplorerUi.setState({ expanded: {} });
  useTabs.getState().restore("p1", []);
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    const scope = (args as { scope?: ObjectScope_Deserialize }).scope;
    switch (cmd) {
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
