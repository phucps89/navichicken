import { QueryClient } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { designState } from "@/features/table-design/designTabState.fixtures";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, DatabaseOptions } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { dropDatabase, type SchemaDialog, useSchemaDialogs } from "../schemaActions";
import { SchemaDialogs } from "./SchemaDialogs";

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

const MYSQL: DatabaseOptions = {
  kind: "my_sql",
  charsets: [
    { name: "latin1", default_collation: "latin1_swedish_ci", collations: ["latin1_bin", "latin1_swedish_ci"] },
    { name: "utf8mb4", default_collation: "utf8mb4_general_ci", collations: ["utf8mb4_bin", "utf8mb4_general_ci"] },
  ],
  default_charset: "utf8mb4",
  default_collation: "utf8mb4_bin",
};
const PG: DatabaseOptions = {
  kind: "postgres",
  roles: ["admin", "app"],
  current_user: "app",
  encodings: ["LATIN1", "UTF8"],
  templates: ["template0", "template1"],
  locales: ["C", "vi_VN.UTF-8"],
};

let calls: { cmd: string; args: Record<string, unknown> }[];
let options: DatabaseOptions;
let outcomes: unknown[];
const done = { kind: "done", value: { executed: 1, total: 1, applied: [], failure: null } };

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  outcomes = [];
  options = MYSQL;
  useSchemaDialogs.setState({ dialog: null });
  useGatedDialogs.setState({ queue: [] });
  useTabs.getState().restore("p1", []);
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    if (cmd === "database_options") return options;
    return outcomes.shift() ?? done;
  });
});

function show(dialog: SchemaDialog) {
  useSchemaDialogs.setState({ dialog });
  return renderWithProviders(
    <>
      <SchemaDialogs />
      <GatedCallHost />
    </>,
  );
}

const field = (key: string) => screen.getByLabelText(t(`schema_dialogs.${key}`));
const optionsOf = (key: string) => within(field(key)).getAllByRole("option").map((o) => o.getAttribute("value"));
const sent = (cmd: string) => calls.find((c) => c.cmd === cmd)?.args;
const submit = (key: string) => screen.getByRole("button", { name: t(`schema_dialogs.${key}`) });

describe("SchemaDialogs", () => {
  it("CreateDatabaseDialog_mysql_filters_collations_by_charset", async () => {
    const user = userEvent.setup();
    show({ kind: "create_database", connection: connection("MySql") });
    await screen.findByLabelText(t("schema_dialogs.charset"));
    expect(field("collation")).toHaveValue("utf8mb4_bin");
    expect(optionsOf("collation")).toEqual(["utf8mb4_bin", "utf8mb4_general_ci"]);
    await user.selectOptions(field("charset"), "latin1");
    expect(optionsOf("collation")).toEqual(["latin1_bin", "latin1_swedish_ci"]);
    expect(field("collation")).toHaveValue("latin1_swedish_ci");
    await user.type(field("name"), "crm");
    await user.click(submit("create"));
    await waitFor(() => expect(useSchemaDialogs.getState().dialog).toBeNull());
    expect(sent("create_database")?.op).toEqual({
      kind: "create_database",
      name: "crm",
      charset: "latin1",
      collation: "latin1_swedish_ci",
      owner: null,
      encoding: null,
      locale: null,
      template: null,
    });
  });

  it("CreateDatabaseDialog_pg_owner_encoding_template", async () => {
    options = PG;
    const user = userEvent.setup();
    show({ kind: "create_database", connection: connection("Postgres") });
    await screen.findByLabelText(t("schema_dialogs.owner"));
    expect(field("owner")).toHaveValue("app");
    await user.type(field("name"), "crm");
    await user.selectOptions(field("encoding"), "UTF8");
    await user.selectOptions(field("template"), "template0");
    await user.selectOptions(field("locale"), "C");
    await user.click(submit("create"));
    await waitFor(() => expect(sent("create_database")).toBeDefined());
    expect(sent("create_database")?.op).toMatchObject({ owner: "app", encoding: "UTF8", template: "template0", locale: "C", charset: null });
  });

  it("has no locale field when no template is listed", async () => {
    options = { ...PG, templates: [] };
    show({ kind: "create_database", connection: connection("Postgres") });
    await screen.findByLabelText(t("schema_dialogs.owner"));
    expect(screen.queryByLabelText(t("schema_dialogs.locale"))).not.toBeInTheDocument();
  });

  it.each([
    ["Postgres", "ệ".repeat(21), "ệ".repeat(22), "63"],
    ["MySql", "ệ".repeat(64), "ệ".repeat(65), "64"],
  ] as const)("refuses a name longer than %s keeps", async (kind, fits, long, max) => {
    const user = userEvent.setup();
    show({ kind: "create_schema", connection: connection(kind), database: "shop" });
    await user.type(field("name"), fits);
    expect(submit("create")).toBeEnabled();
    await user.clear(field("name"));
    await user.type(field("name"), long);
    expect(submit("create")).toBeDisabled();
    expect(screen.getByRole("alert")).toHaveTextContent(t("errors.ddl.name_too_long", { name: long, max }));
  });

  it("alter database waits for a chosen charset and says it affects new tables only", async () => {
    const user = userEvent.setup();
    show({ kind: "alter_database", connection: connection("MySql"), database: "shop" });
    await screen.findByLabelText(t("schema_dialogs.charset"));
    expect(screen.getByText(t("schema_dialogs.alter_database_hint"))).toBeInTheDocument();
    expect(submit("save")).toBeDisabled();
    await user.selectOptions(field("charset"), "latin1");
    await user.click(submit("save"));
    await waitFor(() => expect(sent("alter_database")).toBeDefined());
    expect(sent("alter_database")).toMatchObject({ name: "shop", charset: "latin1", collation: "latin1_swedish_ci" });
  });

  it("DropSchemaDialog_cascade_is_explicit", async () => {
    const user = userEvent.setup();
    show({ kind: "drop_schema", connection: connection("Postgres"), database: "shop", schema: "sales" });
    const cascade = screen.getByRole("checkbox", { name: t("schema_dialogs.cascade") });
    expect(cascade).not.toBeChecked();
    expect(screen.queryByText(t("schema_dialogs.cascade_warning"))).not.toBeInTheDocument();
    await user.click(cascade);
    expect(screen.getByText(t("schema_dialogs.cascade_warning"))).toHaveClass("text-red-600");
    await user.click(cascade);
    await user.click(submit("drop"));
    await waitFor(() => expect(sent("drop_schema")).toBeDefined());
    expect(sent("drop_schema")).toMatchObject({ database: "shop", name: "sales", cascade: false });
  });

  it("rename_table_dialog_calls_rename_table", async () => {
    outcomes = [
      {
        kind: "needs_confirmation",
        token: "tk",
        items: [
          {
            statement_index: 0,
            sql_preview: "RENAME TABLE `shop`.`users` TO `shop`.`people`",
            type_name: null,
            reason: { kind: "prod_write" },
            ddl: { impact: "instant", data_loss: false, explain_key: "mysql_rename_table", params: { from: "users", table: "people" } },
          },
        ],
      },
      done,
    ];
    const id = useTabs.getState().open({ kind: "table_design", title: "Design: users", connId: "c1", design: designState });
    const user = userEvent.setup();
    show({ kind: "rename_table", connection: connection("MySql"), table: designState.table });
    expect(submit("rename")).toBeDisabled();
    await user.clear(field("new_name"));
    await user.type(field("new_name"), "people");
    await user.click(submit("rename"));
    // The backend's warning about views and routines is in the confirmation.
    expect(await screen.findByText(t("ddl.explain.mysql_rename_table", { from: "users", table: "people" }))).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(useSchemaDialogs.getState().dialog).toBeNull());
    expect(calls.filter((c) => c.cmd === "rename_table").at(-1)?.args).toMatchObject({
      table: designState.table,
      newName: "people",
      confirmToken: "tk",
    });
    const tab = useTabs.getState().tabs.find((x) => x.id === id)!;
    expect(tab.design?.table.name).toBe("people");
    expect(tab.title).toBe(t("table_design.tab_title", { name: "people" }));
    expect(tab.designStale).toBe("renamed");
  });

  it.each([
    ["MySql", true],
    ["Postgres", false],
  ] as const)("the rename dialog of a %s table warns about objects naming it: %s", (kind, warns) => {
    show({ kind: "rename_table", connection: connection(kind), table: designState.table });
    expect(screen.queryByText(t("schema_dialogs.mysql_rename_warning")) !== null).toBe(warns);
  });

  /** Design tabs in two databases / schemas, and an object tab; returns their stale marks after the drop. */
  function tabsAround(schema: string | null) {
    const at = (database: string, inSchema: string | null, isNew = false) =>
      useTabs.getState().open({
        kind: "table_design",
        title: "d",
        connId: "c1",
        design: { ...designState, isNew, table: { database, schema: inSchema, name: "users" } },
      });
    const object = useTabs.getState().open({
      kind: "object_edit",
      title: "o",
      connId: "c1",
      objectEdit: { mode: "new", edit: { original: null, kind: "View", database: "shop", schema, text: "", original_fingerprint: null } },
    });
    const ids = [at("shop", schema), at("shop", schema, true), object, at("crm", schema)];
    return () => ids.map((id) => useTabs.getState().tabs.find((x) => x.id === id)?.designStale);
  }

  it("a dropped database marks the tabs inside it", async () => {
    const marks = tabsAround(null);
    renderWithProviders(<SchemaDialogs />);
    await dropDatabase(new QueryClient(), connection("MySql"), "shop");
    expect(marks()).toEqual(["dropped", "dropped", "dropped", undefined]);
  });

  it("a dropped schema marks only the tabs inside it", async () => {
    const marks = tabsAround("sales");
    const other = useTabs.getState().open({
      kind: "table_design",
      title: "p",
      connId: "c1",
      design: { ...designState, table: { database: "shop", schema: "public", name: "users" } },
    });
    const user = userEvent.setup();
    show({ kind: "drop_schema", connection: connection("Postgres"), database: "shop", schema: "sales" });
    await user.click(submit("drop"));
    await waitFor(() => expect(useSchemaDialogs.getState().dialog).toBeNull());
    expect(marks()).toEqual(["dropped", "dropped", "dropped", undefined]);
    expect(useTabs.getState().tabs.find((x) => x.id === other)?.designStale).toBeUndefined();
  });

  const refusal = {
    kind: "done",
    value: { executed: 0, total: 1, applied: [], failure: { statement_index: 0, retry_with_lock: false, error: { code: "ddl.system_object", params: { name: "mysql" }, detail: null } } },
  };

  /** Submits a rename whose answer arrives when the returned function is called. */
  async function submitPending(user: ReturnType<typeof userEvent.setup>) {
    let answer!: (outcome: unknown) => void;
    outcomes = [new Promise((resolve) => (answer = resolve))];
    show({ kind: "rename_table", connection: connection("MySql"), table: designState.table });
    await user.type(field("new_name"), "2");
    await user.click(submit("rename"));
    await waitFor(() => expect(sent("rename_table")).toBeDefined());
    return answer;
  }

  it("cannot be closed while pending, and a late refusal stays in the form", async () => {
    const user = userEvent.setup();
    const answer = await submitPending(user);
    const own = useSchemaDialogs.getState().dialog;
    expect(submit("rename")).toBeDisabled();
    expect(submit("rename")).toHaveAttribute("aria-busy", "true");
    for (const name of [t("common.cancel"), t("common.close")]) expect(screen.getByRole("button", { name })).toBeDisabled();
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: t("common.cancel") }));
    await user.click(document.querySelector<HTMLElement>('[data-slot="dialog-overlay"]')!);
    expect(useSchemaDialogs.getState().dialog).toBe(own);
    answer(refusal);
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.ddl.system_object", { name: "mysql" }));
    expect(useSchemaDialogs.getState().dialog).toBe(own);
    await user.click(screen.getByRole("button", { name: t("common.cancel") }));
    expect(useSchemaDialogs.getState().dialog).toBeNull();
  });

  const later: SchemaDialog = { kind: "create_schema", connection: connection("Postgres"), database: "shop" };

  it("a late success closes only its own dialog", async () => {
    const answer = await submitPending(userEvent.setup());
    act(() => useSchemaDialogs.getState().show(later));
    // The dialog that took its place is not held by the other one's submit.
    expect(screen.getByRole("button", { name: t("common.cancel") })).toBeEnabled();
    await act(async () => answer(done));
    expect(useSchemaDialogs.getState().dialog).toBe(later);
  });

  it("a late refusal of a replaced dialog is still shown", async () => {
    const answer = await submitPending(userEvent.setup());
    act(() => useSchemaDialogs.getState().show(later));
    await act(async () => answer(refusal));
    expect(useSchemaDialogs.getState().dialog).toMatchObject({ kind: "error", error: { error: { code: "ddl.system_object" } } });
  });

  it("keeps the dialog open and shows why the server refused", async () => {
    outcomes = [{ kind: "done", value: { executed: 0, total: 1, applied: [], failure: { statement_index: 0, retry_with_lock: false, error: { code: "ddl.system_object", params: { name: "mysql" }, detail: null } } } }];
    const user = userEvent.setup();
    show({ kind: "rename_table", connection: connection("MySql"), table: designState.table });
    await user.type(field("new_name"), "2");
    await user.click(submit("rename"));
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.ddl.system_object", { name: "mysql" }));
    expect(useSchemaDialogs.getState().dialog).not.toBeNull();
  });
});
