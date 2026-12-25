import { EditorSelection } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { mockIPC } from "@tauri-apps/api/mocks";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import type { Tab } from "@/app/tabsStore";
import { useTabs } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { explorerKeys } from "@/features/explorer/queries";
import { I18nextProvider } from "react-i18next";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, EditorTab_Serialize, RunMode, RunOutcome_Serialize, SavedQuery_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { fromEditorTabs, toEditorTabs } from "./autosave";
import { SqlEditorTab } from "./SqlEditorTab";

const t = i18n.getFixedT("en");

const conn: ConnectionView_Serialize = {
  config: {
    id: "c1",
    name: "shop-dev",
    kind: "MySql",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "db", port: 3306 } },
    auth: { username: "app", method: "Password" },
    default_database: "shop",
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

// Vietnamese and an emoji before the cursor: UTF-16 offsets differ from bytes and code points.
const SCRIPT = "-- Tiếng Việt 🐔 ghi chú\nSELECT 1;\nSELECT 'phở 🍜' AS món;\n";

let runs: { script: string; mode: RunMode; confirmToken: string | null }[];
let outcome: RunOutcome_Serialize;
let runError: unknown;
let released: string[];
let sessionsOpened: { connId: string; database: string | null }[];
let savedQueries: SavedQuery_Serialize[];
/** The session's current database as `session_state` reports it (changes after a `USE`). */
let sessionDb: string | null;
/** What `list_databases` answers. */
let databases: string[];

const completed: RunOutcome_Serialize = {
  kind: "completed",
  statements: [
    {
      index: 0,
      results: [
        {
          kind: "rows",
          result_id: "r1",
          columns: [
            {
              name: "món",
              db_type: "VARCHAR",
              nullable: true,
              is_primary_key: false,
              source_table: null,
              source_column: null,
            },
          ],
          source_columns: [null],
          first_page: [[{ t: "text", v: "phở 🍜" }]],
          total_buffered: 1,
          has_more: false,
          truncated: false,
          elapsed_ms: 12,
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

function tab(): Tab {
  return { id: "t1", kind: "sql", title: "Query 1", connId: "c1", database: "shop", content: SCRIPT, cursor: 0 };
}

/** While true, `list_connections` never answers (the list is still loading). */
let connectionsPending: boolean;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  connectionsPending = false;
  runs = [];
  outcome = completed;
  runError = null;
  released = [];
  sessionsOpened = [];
  savedQueries = [];
  sessionDb = "shop";
  databases = ["shop", "crm"];
  useTabs.getState().restore("p1", [tab()]);
  useSessions.getState().reset();
  useSessions.getState().opened({
    conn_id: "c1",
    server: { product: "MySQL", version: "8.0.36" },
    via_tunnel: false,
    warnings: [],
  });
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return connectionsPending ? new Promise(() => undefined) : [conn];
      case "list_groups":
        return [];
      case "open_editor_session":
        sessionsOpened.push({ connId: a.connId as string, database: a.database as string | null });
        return `s${sessionsOpened.length}`;
      case "release_result":
        released.push(a.resultId as string);
        return null;
      case "close_editor_session":
        return null;
      case "session_state":
        return { in_transaction: false, manual_tx: false, database: sessionDb };
      case "list_databases":
        return databases;
      case "completion_schema":
        return [{ schema: null, name: "users", columns: ["id", "name"] }];
      case "list_saved_queries":
        return savedQueries;
      case "save_query": {
        const q = a.query as SavedQuery_Serialize;
        savedQueries = [...savedQueries.filter((x) => x.id !== q.id), q];
        return null;
      }
      case "run_script":
        if (runError) throw runError;
        runs.push({ script: a.script as string, mode: a.mode as RunMode, confirmToken: a.confirmToken as string | null });
        return outcome;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

/** The editor's view, once the session is open (the run shortcut needs it). */
async function editor(): Promise<EditorView> {
  renderWithProviders(<SqlEditorTab tab={tab()} active />);
  await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
  await waitFor(() => expect(screen.getByRole("toolbar", { name: t("editor.toolbar") })).toHaveTextContent("shop-dev"));
  const content = document.querySelector(".cm-content") as HTMLElement;
  const view = EditorView.findFromDOM(content);
  expect(view).not.toBeNull();
  return view!;
}

function press(view: EditorView, init: KeyboardEventInit) {
  act(() => {
    view.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  });
}

describe("SqlEditorTab", () => {
  it("run_shortcut_sends_cursor_offset_in_utf16", async () => {
    const view = await editor();
    expect(view.state.doc.toString()).toBe(SCRIPT);

    // Cursor inside the second SELECT, after the emoji line.
    const offset = SCRIPT.indexOf("'phở") + 3;
    act(() => view.dispatch({ selection: EditorSelection.cursor(offset) }));
    press(view, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(runs).toHaveLength(1));
    expect(runs[0]).toEqual({ script: SCRIPT, mode: { kind: "at_cursor", offset_utf16: offset }, confirmToken: null });
    // Not the byte offset, not the code point offset.
    expect(new TextEncoder().encode(SCRIPT.slice(0, offset)).length).not.toBe(offset);
    expect([...SCRIPT.slice(0, offset)].length).not.toBe(offset);
    // A run that returned rows opens its first result set.
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: t("results.result_n", { n: 1 }) })).toHaveAttribute("aria-selected", "true"),
    );
    expect(screen.getByRole("cell", { name: "phở 🍜" })).toBeInTheDocument();
    expect(screen.getByText(/Statement 1 · 1 row · 12 ms/)).toBeInTheDocument();

    // A selection runs the selected text, by UTF-16 offsets.
    const start = SCRIPT.indexOf("SELECT 'phở");
    const end = SCRIPT.lastIndexOf(";");
    act(() => view.dispatch({ selection: EditorSelection.range(start, end) }));
    press(view, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(runs).toHaveLength(2));
    expect(runs[1]!.mode).toEqual({ kind: "selection", start_utf16: start, end_utf16: end });

    // Ctrl+Shift+Enter runs everything.
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(runs).toHaveLength(3));
    expect(runs[2]!.mode).toEqual({ kind: "all" });
  });

  it("shows result sets and messages, and maps an unknown-outcome timeout", async () => {
    outcome = {
      ...completed,
      statements: [
        ...completed.statements,
        { index: 1, results: [{ kind: "affected", rows: 3, last_insert_id: null, elapsed_ms: 5 }] },
        {
          index: 2,
          results: [
            {
              kind: "error",
              error: { code: "run.timeout", params: { secs: "30", outcome_unknown: "true" }, detail: null },
              elapsed_ms: 30000,
            },
          ],
        },
      ],
    };
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    // A statement failed: the messages are shown first.
    const messages = await screen.findByRole("tabpanel", { name: t("results.messages") });
    expect(within(messages).getByText(t("results.affected", { n: 2, count: 3, ms: 5 }))).toBeInTheDocument();
    expect(within(messages).getByText(new RegExp(t("errors.run.timeout_outcome_unknown", { secs: "30" }).slice(0, 40)))).toBeInTheDocument();
    expect(within(messages).getByText(t("results.done", { count: 3, ms: 30017, tx: t("editor.tx.autocommit") }))).toBeInTheDocument();

    // Radix tabs switch on mouse down.
    fireEvent.mouseDown(screen.getByRole("tab", { name: t("results.result_n", { n: 1 }) }), { button: 0 });
    expect(screen.getByRole("cell", { name: "phở 🍜" })).toBeInTheDocument();
    expect(screen.getByRole("columnheader", { name: "món" })).toBeInTheDocument();
  });

  it("formats the script with Ctrl+Shift+F and keeps the tab's text in step", async () => {
    const view = await editor();
    act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: "select id,name from users where id=1" } }));
    press(view, { key: "F", code: "KeyF", keyCode: 70, ctrlKey: true, shiftKey: true });
    const formatted = "select\n  id,\n  name\nfrom\n  users\nwhere\n  id = 1";
    // The formatter is loaded on first use.
    await waitFor(() => expect(view.state.doc.toString()).toBe(formatted), { timeout: 4000 });
    expect(useTabs.getState().tabs[0]!.content).toBe(formatted);
    expect(runs).toHaveLength(0);
  });

  it("a run with only an error opens the messages; a rerun releases the previous results", async () => {
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: t("results.result_n", { n: 1 }) })).toHaveAttribute("aria-selected", "true"),
    );
    expect(released).toEqual([]);

    outcome = {
      kind: "completed",
      statements: [
        {
          index: 0,
          results: [{ kind: "error", error: { code: "db.server_error", params: {}, detail: "syntax" }, elapsed_ms: 1 }],
        },
      ],
      in_transaction: false,
      warnings: [],
    };
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(runs).toHaveLength(2));
    // The first run's result buffer is dropped on the backend.
    expect(released).toEqual(["r1"]);
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: t("results.messages") })).toHaveAttribute("aria-selected", "true"),
    );
    expect(screen.queryByRole("tab", { name: t("results.result_n", { n: 1 }) })).toBeNull();
    expect(screen.getByRole("tabpanel")).toHaveTextContent("syntax");
    // English plurals: one statement, not "1 statements".
    expect(screen.getByRole("tabpanel")).toHaveTextContent("Done: 1 statement in 1 ms");
  });

  it("opens its session only once the tab is shown", async () => {
    // A restored tab behind another one.
    useTabs.getState().restore("p1", [{ ...tab(), id: "other" }, tab()]);
    function Harness() {
      const active = useTabs((s) => s.activeId === "t1");
      return <SqlEditorTab tab={tab()} active={active} />;
    }
    renderWithProviders(<Harness />);
    await screen.findByRole("toolbar", { name: t("editor.toolbar") });
    await new Promise((r) => setTimeout(r, 50));
    expect(sessionsOpened).toEqual([]);
    act(() => useTabs.getState().activate("t1"));
    await waitFor(() => expect(sessionsOpened).toEqual([{ connId: "c1", database: "shop" }]));
    // Hiding it again keeps the session.
    act(() => useTabs.getState().activate("other"));
    await new Promise((r) => setTimeout(r, 50));
    expect(sessionsOpened).toHaveLength(1);
  });

  it("shows the statement a run-alone error names", async () => {
    runError = {
      code: "run.lexer_mode_change_must_run_alone",
      params: { statement_index: "0", statement_preview: "SET sql_mode = 'ANSI'", hint: "run_statement_alone" },
      detail: null,
    };
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    const messages = await screen.findByRole("tabpanel");
    await waitFor(() => expect(messages).toHaveTextContent("SET sql_mode = 'ANSI'"));
  });

  it("confirms with the token and runs the same script and mode again", async () => {
    const user = userEvent.setup();
    const drop: RunOutcome_Serialize = {
      kind: "needs_confirmation",
      token: "tok-1",
      items: [
        {
          statement_index: 1,
          sql_preview: "DROP TABLE users",
          reason: { kind: "dangerous", reason: { t: "drop_table", v: { name: "users" } } },
          type_name: "users",
          ddl: null,
        },
      ],
    };
    outcome = drop;
    const view = await editor();
    const offset = SCRIPT.indexOf("SELECT 1") + 2;
    act(() => view.dispatch({ selection: EditorSelection.cursor(offset) }));
    press(view, { key: "Enter", ctrlKey: true });

    const dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(dialog).toHaveTextContent("DROP TABLE users");
    expect(dialog).toHaveTextContent("shop-dev");
    expect(within(dialog).getByText(t("env.dev"))).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: t("common.cancel") })).toHaveFocus();
    // The text changes behind the dialog: the confirmed run is still the script that was asked about.
    act(() => view.dispatch({ changes: { from: 0, insert: "-- edited\n" } }));

    // The backend asks again (e.g. another token): the new items are shown.
    outcome = { ...drop, token: "tok-2" };
    await user.type(within(dialog).getByRole("textbox"), "users");
    await user.click(within(dialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(runs).toHaveLength(2));
    expect(runs[1]).toEqual({ script: SCRIPT, mode: { kind: "at_cursor", offset_utf16: offset }, confirmToken: "tok-1" });

    const again = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(within(again).getByRole("button", { name: t("safety.confirm.confirm") })).toBeDisabled();
    outcome = completed;
    await user.type(within(again).getByRole("textbox"), "users");
    await user.click(within(again).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(runs).toHaveLength(3));
    expect(runs[2]).toEqual({ script: SCRIPT, mode: { kind: "at_cursor", offset_utf16: offset }, confirmToken: "tok-2" });
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(await screen.findByRole("cell", { name: "phở 🍜" })).toBeInTheDocument();
  });

  it("cancelling drops the token: nothing runs and the next run asks again", async () => {
    const user = userEvent.setup();
    outcome = {
      kind: "needs_confirmation",
      token: "tok",
      items: [{ statement_index: 0, sql_preview: "UPDATE users SET a = 1 WHERE id = 1", reason: { kind: "prod_write" }, type_name: null, ddl: null }],
    };
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    const dialog = await screen.findByRole("alertdialog");
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(runs).toHaveLength(1);
    expect(await screen.findByText(t("results.confirm_cancelled"))).toBeInTheDocument();

    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(runs).toHaveLength(2));
    expect(runs[1]!.confirmToken).toBeNull();
    // Escape cancels too.
    await screen.findByRole("alertdialog");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(runs).toHaveLength(2);
  });

  it("a confirmation is dropped with a message when the tab's session changes", async () => {
    const user = userEvent.setup();
    outcome = {
      kind: "needs_confirmation",
      token: "tok",
      items: [{ statement_index: 0, sql_preview: "DELETE FROM users", reason: { kind: "prod_write" }, type_name: null, ddl: null }],
    };
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    await screen.findByRole("alertdialog");
    // The connection closes: the session the token belongs to is gone.
    act(() => useSessions.getState().closed("c1"));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(await screen.findByText(t("results.confirm_expired"))).toBeInTheDocument();
    expect(runs).toHaveLength(1);
    // Reopened: a run asks again, without the old token.
    act(() =>
      useSessions.getState().opened({
        conn_id: "c1",
        server: { product: "MySQL", version: "8.0.36" },
        via_tunnel: false,
        warnings: [],
      }),
    );
    await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: t("editor.run") }));
    await waitFor(() => expect(runs).toHaveLength(2));
    expect(runs[1]!.confirmToken).toBeNull();
  });

  it("asks to confirm even before the connection list has loaded, assuming Prod", async () => {
    connectionsPending = true;
    outcome = {
      kind: "needs_confirmation",
      token: "tok",
      items: [{ statement_index: 0, sql_preview: "DELETE FROM users", reason: { kind: "prod_write" }, type_name: null, ddl: null }],
    };
    const user = userEvent.setup();
    renderWithProviders(<SqlEditorTab tab={tab()} active />);
    await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: t("editor.run") }));
    const dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(dialog).toHaveTextContent("c1");
    expect(within(dialog).getByText(t("env.prod"))).toBeInTheDocument();
  });

  it("Ctrl+S saves the query in the editor but applies grid edits in an editable result", async () => {
    const users = { database: "shop", schema: null, name: "users" };
    outcome = {
      kind: "completed",
      statements: [
        {
          index: 0,
          results: [
            {
              kind: "rows",
              result_id: "r-users",
              columns: [
                { name: "id", db_type: "INT", nullable: false, is_primary_key: true, source_table: users, source_column: "id" },
              ],
              source_columns: ["id"],
              first_page: [[{ t: "int", v: 7 }]],
              total_buffered: 1,
              has_more: false,
              truncated: false,
              elapsed_ms: 1,
              editable_table: users,
              key_columns: ["id"],
              read_only_reason: null,
              from_only: false,
            },
          ],
        },
      ],
      in_transaction: false,
      warnings: [],
    };
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    const grid = await screen.findByRole("region", { name: t("results.result_n", { n: 1 }) });

    // In the grid: the apply shortcut (nothing pending: a hint), no save prompt.
    fireEvent.keyDown(grid, { key: "s", ctrlKey: true });
    expect(await screen.findByText(t("edit.nothing_to_apply"))).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: t("saved.save_title") })).toBeNull();
    fireEvent.click(within(grid).getByRole("cell", { name: "7" }), { ctrlKey: true });
    fireEvent.keyDown(grid, { key: "Delete", ctrlKey: true });
    expect(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) })).toBeEnabled();

    // In the editor: save query.
    press(view, { key: "s", ctrlKey: true });
    expect(await screen.findByRole("dialog", { name: t("saved.save_title") })).toBeInTheDocument();
  });

  it("a blocked statement is reported by number with the read-only reason", async () => {
    outcome = { kind: "blocked", statement_index: 2, code: "safety.read_only_blocked" };
    const view = await editor();
    press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
    const messages = await screen.findByRole("tabpanel", { name: t("results.messages") });
    expect(messages).toHaveTextContent(
      t("results.blocked", { n: 3, message: t("errors.safety.read_only_blocked") }),
    );
  });

  it("save_query_prompts_name_first_time_only", async () => {
    const user = userEvent.setup();
    function Harness() {
      const current = useTabs((s) => s.tabs.find((x) => x.id === "t1")!);
      return <SqlEditorTab tab={current} active />;
    }
    renderWithProviders(<Harness />);
    await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
    const view = EditorView.findFromDOM(document.querySelector(".cm-content") as HTMLElement)!;

    // ⌘/Ctrl+S must not reach the webview's own "save page".
    const first = new KeyboardEvent("keydown", { key: "s", ctrlKey: true, bubbles: true, cancelable: true });
    act(() => {
      view.contentDOM.dispatchEvent(first);
    });
    expect(first.defaultPrevented).toBe(true);

    // First save: asks for a name, then stores the text on the tab's connection.
    const dialog = await screen.findByRole("dialog", { name: t("saved.save_title") });
    await user.type(within(dialog).getByRole("textbox", { name: t("saved.name") }), "Đơn hàng 🍜");
    await user.click(within(dialog).getByRole("button", { name: t("common.save") }));
    await waitFor(() => expect(savedQueries).toHaveLength(1));
    expect(savedQueries[0]).toMatchObject({ name: "Đơn hàng 🍜", connection_id: "c1", database: "shop", sql: SCRIPT });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const id = savedQueries[0]!.id;
    expect(useTabs.getState().tabs[0]).toMatchObject({ savedQueryId: id, title: "Đơn hàng 🍜" });

    // Later saves update that query silently: no dialog, same id and name.
    act(() => view.dispatch({ changes: { from: view.state.doc.length, insert: "SELECT 2;\n" } }));
    press(view, { key: "s", ctrlKey: true });
    await waitFor(() => expect(savedQueries[0]!.sql).toBe(`${SCRIPT}SELECT 2;\n`));
    expect(savedQueries).toHaveLength(1);
    expect(savedQueries[0]).toMatchObject({ id, name: "Đơn hàng 🍜" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("a restored tab bound to a saved query saves it silently, and asks again when it was deleted", async () => {
    const existing: SavedQuery_Serialize = {
      id: "q-1",
      name: "Đã lưu",
      connection_id: "c1",
      database: "shop",
      sql: "SELECT old",
      updated_at: "2026-12-12T10:00:00Z",
    };
    savedQueries = [existing];
    useTabs.getState().restore("p1", [{ ...tab(), savedQueryId: "q-1" }]);
    function Harness() {
      const current = useTabs((s) => s.tabs.find((x) => x.id === "t1")!);
      return <SqlEditorTab tab={current} active />;
    }
    renderWithProviders(<Harness />);
    await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
    const view = EditorView.findFromDOM(document.querySelector(".cm-content") as HTMLElement)!;

    press(view, { key: "s", ctrlKey: true });
    await waitFor(() => expect(savedQueries[0]!.sql).toBe(SCRIPT));
    expect(savedQueries).toHaveLength(1);
    expect(savedQueries[0]).toMatchObject({ id: "q-1", name: "Đã lưu" });
    expect(screen.queryByRole("dialog")).toBeNull();

    // The saved query was deleted since: the next save asks for a name.
    savedQueries = [];
    press(view, { key: "s", ctrlKey: true });
    expect(await screen.findByRole("dialog", { name: t("saved.save_title") })).toBeInTheDocument();
  });

  describe("saved queries follow the database", () => {
    function Harness() {
      const current = useTabs((s) => s.tabs.find((x) => x.id === "t1")!);
      return <SqlEditorTab tab={current} active />;
    }
    async function mounted() {
      renderWithProviders(<Harness />);
      await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
      return EditorView.findFromDOM(document.querySelector(".cm-content") as HTMLElement)!;
    }
    /** Runs the script after which the session reports `db` (as a `USE db` would). */
    async function use(view: EditorView, db: string) {
      sessionDb = db;
      const before = runs.length;
      press(view, { key: "Enter", ctrlKey: true, shiftKey: true });
      await waitFor(() => expect(runs).toHaveLength(before + 1));
      await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
    }

    it("a new saved query records the session's current database after USE", async () => {
      const user = userEvent.setup();
      const view = await mounted();
      await use(view, "crm");
      press(view, { key: "s", ctrlKey: true });
      const dialog = await screen.findByRole("dialog", { name: t("saved.save_title") });
      await user.type(within(dialog).getByRole("textbox", { name: t("saved.name") }), "Khách");
      await user.click(within(dialog).getByRole("button", { name: t("common.save") }));
      await waitFor(() => expect(savedQueries).toHaveLength(1));
      expect(savedQueries[0]).toMatchObject({ name: "Khách", connection_id: "c1", database: "crm" });
    });

    it("a re-save keeps the stored database until the tab moves to another one", async () => {
      // Bound to the connection only: it opens on the default database (shop).
      savedQueries = [
        { id: "q-1", name: "Chung", connection_id: "c1", database: null, sql: "SELECT 1", updated_at: "2026-12-12T10:00:00Z" },
      ];
      useTabs.getState().restore("p1", [{ ...tab(), savedQueryId: "q-1" }]);
      const view = await mounted();
      press(view, { key: "s", ctrlKey: true });
      await waitFor(() => expect(savedQueries[0]!.sql).toBe(SCRIPT));
      expect(savedQueries[0]!.database).toBeNull();

      // USE crm: the query moves to crm's folder.
      await use(view, "crm");
      press(view, { key: "s", ctrlKey: true });
      await waitFor(() => expect(savedQueries[0]!.database).toBe("crm"));
      expect(savedQueries).toHaveLength(1);
      expect(screen.queryByRole("dialog")).toBeNull();
    });

    it("a saved query whose database is gone opens on the connection's default, with a warning", async () => {
      useTabs.getState().restore("p1", [{ ...tab(), database: "gone", verifyDatabase: true, savedQueryId: "q-1" }]);
      await mounted();
      const warning = await screen.findByRole("status");
      expect(warning).toHaveTextContent(t("editor.database_missing", { db: "gone" }));
      expect(sessionsOpened.map((o) => o.database)).toEqual(["shop"]);
      expect(useTabs.getState().tabs[0]).toMatchObject({ database: null, verifyDatabase: undefined });
      // Non-blocking: the editor works; the warning can be dismissed.
      await userEvent.setup().click(within(warning).getByRole("button", { name: t("common.close") }));
      expect(screen.queryByRole("status")).toBeNull();
    });

    it("a database created since the list was cached is not reported missing", async () => {
      // The explorer cached the list (fresh for 5 minutes) before CREATE DATABASE fresh.
      databases = ["shop", "crm", "fresh"];
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      client.setQueryData(explorerKeys.databases("c1"), ["shop", "crm"]);
      useTabs.getState().restore("p1", [{ ...tab(), database: "fresh", verifyDatabase: true, savedQueryId: "q-1" }]);
      render(
        <QueryClientProvider client={client}>
          <I18nextProvider i18n={i18n}>
            <Harness />
          </I18nextProvider>
        </QueryClientProvider>,
      );
      await waitFor(() => expect(screen.getByRole("button", { name: t("editor.run") })).toBeEnabled());
      expect(sessionsOpened.map((o) => o.database)).toEqual(["fresh"]);
      expect(screen.queryByRole("status")).toBeNull();
      expect(useTabs.getState().tabs[0]).toMatchObject({ database: "fresh", verifyDatabase: undefined });
    });

    it("re-saving a query whose database was missing keeps that database", async () => {
      savedQueries = [
        { id: "q-1", name: "Cũ", connection_id: "c1", database: "gone", sql: "SELECT 1", updated_at: "2026-12-12T10:00:00Z" },
      ];
      useTabs.getState().restore("p1", [{ ...tab(), database: "gone", verifyDatabase: true, savedQueryId: "q-1" }]);
      const view = await mounted();
      await screen.findByRole("status");
      // The tab runs on the default database meanwhile, but ⌘S does not move the query there.
      press(view, { key: "s", ctrlKey: true });
      await waitFor(() => expect(savedQueries[0]!.sql).toBe(SCRIPT));
      expect(savedQueries[0]!.database).toBe("gone");
    });

    it("after a restart, re-saving a query whose database was missing still keeps that database", async () => {
      savedQueries = [
        { id: "q-1", name: "Cũ", connection_id: "c1", database: "gone", sql: "SELECT 1", updated_at: "2026-12-12T10:00:00Z" },
      ];
      useTabs.getState().restore("p1", [{ ...tab(), database: "gone", verifyDatabase: true, savedQueryId: "q-1" }]);
      const first = renderWithProviders(<Harness />);
      await screen.findByRole("status");
      // What autosave stores, read back after the app restarts.
      const stored = JSON.parse(JSON.stringify(toEditorTabs(useTabs.getState().tabs))) as EditorTab_Serialize[];
      first.unmount();
      useTabs.getState().restore("p1", fromEditorTabs(stored));
      expect(useTabs.getState().tabs[0]).toMatchObject({ database: null, missingDatabase: "gone" });

      const view = await mounted();
      // Still on the default database, still warned about.
      expect(screen.getByRole("status")).toHaveTextContent(t("editor.database_missing", { db: "gone" }));
      expect(sessionsOpened.at(-1)?.database).not.toBe("gone");
      press(view, { key: "s", ctrlKey: true });
      await waitFor(() => expect(savedQueries[0]!.sql).toBe(SCRIPT));
      expect(savedQueries[0]!.database).toBe("gone");
    });

    it("a saved query whose database exists opens its session there", async () => {
      useTabs.getState().restore("p1", [{ ...tab(), database: "crm", verifyDatabase: true, savedQueryId: "q-1" }]);
      await mounted();
      expect(sessionsOpened.map((o) => o.database)).toEqual(["crm"]);
      expect(screen.queryByRole("status")).toBeNull();
    });
  });

  it("the editor takes code as typed (no spell check, autocorrect or capitalisation)", async () => {
    const view = await editor();
    for (const [name, value] of [["spellcheck", "false"], ["autocorrect", "off"], ["autocapitalize", "off"], ["autocomplete", "off"]]) {
      expect(view.contentDOM).toHaveAttribute(name!, value!);
    }
  });
});
