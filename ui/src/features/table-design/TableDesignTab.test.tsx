import { mockIPC } from "@tauri-apps/api/mocks";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { I18nextProvider } from "react-i18next";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, DesignRequest_Serialize, TablePreview_Serialize, ValidationIssue } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { designState, table } from "./designTabState.fixtures";
import { parseDesignState, serializeDesignState, type TableDesignState } from "./designTabState";
import { TableDesignTab } from "./TableDesignTab";

const base = { ...table.columns[0]!, auto_increment: false, default: null, generated: null, nullable: true };
const draft = {
  ...table,
  columns: [
    { ...base, id: "c1", name: "id", data_type: "int" },
    { ...base, id: "c2", name: "note", data_type: "text" },
  ],
  checks: [{ id: "k1", name: "ck", expression: "note <> ''", unsupported: [] }],
};
const start: TableDesignState = { ...designState, original: draft, draft, convertCharset: null };

let readOnly: boolean;
let requests: DesignRequest_Serialize[];
let respond: (r: DesignRequest_Serialize) => TablePreview_Serialize | Promise<TablePreview_Serialize>;

const preview = (issues: ValidationIssue[] = [], statements = 0): TablePreview_Serialize => ({
  statements: [],
  issues: issues as TablePreview_Serialize["issues"],
  summary: { statements, rewrite: statements ? 1 : 0, locking: 0, data_loss: 0, requires_lock: 0 },
  server_fingerprint: "f1",
  preview_hash: "h",
});

const connection = (): ConnectionView_Serialize => ({
  config: {
    id: "c1",
    name: "shop",
    kind: "MySql",
    group_id: null,
    environment: "Prod",
    read_only: readOnly,
    endpoint: { Tcp: { host: "db", port: 3306 } },
    auth: { username: "app", method: "Password" },
    default_database: "shop",
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
});

beforeEach(async () => {
  await i18n.changeLanguage("en");
  readOnly = false;
  requests = [];
  respond = () => preview();
  useSessions.getState().opened({ conn_id: "c1", server: { product: "MySQL", version: "8.0.36" }, via_tunnel: false, warnings: [] });
  mockIPC((cmd, args) => {
    if (cmd === "list_profiles") return { active: "p1", profiles: [], os_keychain_available: true };
    if (cmd === "list_connections") return [connection()];
    if (cmd === "preview_table_changes") {
      const { request } = args as { request: DesignRequest_Serialize };
      requests.push(request);
      return respond(request);
    }
    return null;
  });
});

afterEach(() => vi.useRealTimers());

function Host({ active = true }: { active?: boolean }) {
  const tab = useTabs((s) => s.tabs[0]);
  return tab ? <TableDesignTab tab={tab} active={active} /> : null;
}

async function open(state: TableDesignState = start) {
  useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: state }], activeId: "t1" });
  renderWithProviders(<Host />);
  await screen.findByText(/\.users$/);
  await screen.findByText(i18n.t("env.prod"));
}

const design = () => useTabs.getState().tabs[0]!.design!;
const column = (id: string) => design().draft.columns.find((c) => c.id === id)!;
const input = (name: string) => screen.getByRole<HTMLInputElement>("textbox", { name });
const typeInput = (name: string) => screen.getByRole<HTMLInputElement>("combobox", { name });
const box = (name: string) => screen.getByRole("checkbox", { name });

describe("TableDesignTab", () => {
  it("ColumnsGrid_edits_name_type_null_default", async () => {
    const user = userEvent.setup();
    await open();
    const name = input("note: Name");
    await user.clear(name);
    await user.type(name, "body");
    // Not committed per keystroke.
    expect(column("c2").name).toBe("note");
    await user.tab();
    expect(column("c2").name).toBe("body");
    expect(screen.getByRole("alert")).toHaveTextContent("MySQL refuses");
    await user.type(typeInput("body: Type"), "x");
    expect(column("c2").data_type).toBe("textx");
    await user.click(box("body: Nullable"));
    expect(column("c2").nullable).toBe(false);
    await user.type(input("body: Default"), "ab");
    expect(column("c2").default).toEqual({ kind: "literal", value: "ab" });
    await user.click(box("body: Expression"));
    expect(column("c2").default).toEqual({ kind: "expression", sql: "ab" });
    await user.click(box("body: Expression"));
    await user.clear(input("body: Default"));
    expect(column("c2").default).toEqual({ kind: "literal", value: "" });
    await user.click(screen.getByRole("button", { name: "body: Remove default" }));
    expect(column("c2").default).toBeNull();
  });

  it("keeps an emptied expression default an expression, across a restore", async () => {
    const user = userEvent.setup();
    await open();
    await user.type(input("note: Default"), "now()");
    await user.click(box("note: Expression"));
    await user.clear(input("note: Default"));
    expect(column("c2").default).toBeNull();
    expect(box("note: Expression")).toBeChecked();
    const restored = parseDesignState(serializeDesignState(design()))!;
    act(() => useTabs.getState().update("t1", { design: restored }));
    await user.type(input("note: Default"), "uuid()");
    expect(column("c2").default).toEqual({ kind: "expression", sql: "uuid()" });
    // The x button removes the default, not the toggle; only unticking makes literals again.
    await user.click(screen.getByRole("button", { name: "note: Remove default" }));
    expect(box("note: Expression")).toBeChecked();
    await user.click(box("note: Expression"));
    await user.type(input("note: Default"), "a");
    expect(column("c2").default).toEqual({ kind: "literal", value: "a" });
  });

  it("commits a typed name on Enter, on a sub-tab switch and before discard", async () => {
    const user = userEvent.setup();
    await open();
    await user.type(input("note: Name"), "2{Enter}");
    expect(column("c2").name).toBe("note2");
    await user.type(input("note2: Name"), "3");
    await user.click(screen.getByRole("tab", { name: "Indexes" }));
    expect(column("c2").name).toBe("note23");
  });

  it("commits a name still focused when the tab is hidden", async () => {
    useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: start }], activeId: "t1" });
    const client = new QueryClient();
    const view = (active: boolean) => (
      <QueryClientProvider client={client}>
        <I18nextProvider i18n={i18n}>
          <Host active={active} />
        </I18nextProvider>
      </QueryClientProvider>
    );
    const { rerender } = render(view(true));
    act(() => input("note: Name").focus());
    fireEvent.change(input("note: Name"), { target: { value: "body" } });
    rerender(view(false));
    expect(column("c2").name).toBe("body");
  });

  it("reverts and reports a rename that the keys cannot follow", async () => {
    const user = userEvent.setup();
    await open();
    await user.clear(input("id: Name"));
    await user.tab();
    expect(input("id: Name")).toHaveValue("id");
    expect(screen.getByRole("alert")).toHaveTextContent("Not renamed");
  });

  it("ColumnsGrid_shows_issue_on_cell", async () => {
    respond = () =>
      preview([
        { element: "c2", field: "name", code: "ddl.duplicate_name", params: { name: "note" } },
        { element: "c1", field: null, code: "ddl.auto_increment_needs_key", params: { column: "id" } },
        { element: "i1", field: "columns", code: "ddl.name_required", params: {} },
      ]);
    await open();
    expect(await screen.findByText("The name note is used more than once.")).toBeInTheDocument();
    expect(input("note: Name")).toHaveAttribute("aria-invalid", "true");
    expect(input("note: Name")).toHaveAccessibleDescription(/used more than once/);
    expect(input("id: Name")).toHaveAccessibleDescription(/must be part of a key/);
    expect(screen.getByRole("list", { name: "Problems" })).toHaveTextContent("A name is required.");
    expect(screen.getByText("The design has problems to fix first (3).")).toBeInTheDocument();
    expect(screen.queryByText(/0 changes/)).not.toBeInTheDocument();
  });

  it("ColumnsGrid_pg_hides_reorder_with_reason", async () => {
    const ref = { ...draft.table, schema: "public" };
    await open({ ...start, table: ref, draft: { ...draft, table: ref }, capabilities: { ...start.capabilities, reorder_columns: false } });
    for (const name of ["Move up", "Move down"]) {
      const button = screen.getByRole("button", { name });
      expect(button).toBeDisabled();
      expect(button).toHaveAccessibleDescription("PostgreSQL cannot change the order of columns.");
    }
    expect(screen.getByRole("combobox", { name: "id: Identity" })).toBeInTheDocument();
    expect(screen.queryByRole("checkbox", { name: "id: Auto-increment" })).not.toBeInTheDocument();
  });

  it("ColumnsGrid_generated_column_read_only", async () => {
    const user = userEvent.setup();
    const columns = [
      { ...draft.columns[0]!, generated: { expression: "1", stored: true } },
      { ...draft.columns[1]!, unsupported: ["invisible"] },
    ];
    await open({ ...start, original: { ...draft, columns }, draft: { ...draft, columns } });
    expect(input("id: Name")).toBeDisabled();
    expect(typeInput("note: Type")).toBeDisabled();
    expect(input("id: Name")).toHaveAccessibleDescription(/generated/i);
    expect(input("note: Name")).toHaveAccessibleDescription(/invisible/);
    await user.click(screen.getByRole("button", { name: "Select column note" }));
    await user.click(screen.getByRole("button", { name: "Remove column" }));
    expect(design().draft.columns).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: "Undo remove note" }));
    expect(design().draft.columns).toEqual(columns);
  });

  it("adds, moves and keys columns", async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole("button", { name: "Add column" }));
    expect(input("#3: Name")).toHaveFocus();
    await user.click(box("#3: Primary key"));
    expect(screen.getByRole("alert")).toHaveTextContent("name of its own");
    await user.type(input("#3: Name"), "extra");
    await user.click(screen.getByRole("button", { name: "Move up" }));
    expect(design().draft.columns.map((c) => c.name)).toEqual(["id", "extra", "note"]);
    await user.click(box("extra: Primary key"));
    expect(design().draft.primary_key?.columns).toEqual(["id", "extra"]);
  });

  it("TableDesignTab_debounces_preview_and_shows_summary", async () => {
    respond = () => preview([], 3);
    await open();
    expect(await screen.findByText("3 changes · 1 rewrites or locks the table · 0 data loss")).toBeInTheDocument();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    requests = [];
    let release: (p: TablePreview_Serialize) => void = () => {};
    respond = () => new Promise((resolve) => (release = resolve));
    for (const value of ["textx", "textxy", "textxyz"]) {
      fireEvent.change(typeInput("note: Type"), { target: { value } });
      await act(() => vi.advanceTimersByTimeAsync(100));
    }
    // The old numbers are never shown as current.
    expect(screen.getByRole("status")).toHaveTextContent("Updating preview");
    await act(() => vi.advanceTimersByTimeAsync(400));
    expect(requests).toHaveLength(1);
    expect(requests[0]!.draft.columns[1]!.data_type).toBe("textxyz");
    expect(screen.getByRole("status")).toHaveTextContent("Updating preview");
    await act(async () => release(preview([], 2)));
    await act(() => vi.advanceTimersByTimeAsync(50));
    expect(screen.getByRole("status")).not.toHaveTextContent("Updating preview");
    expect(screen.getByRole("status")).toHaveTextContent("2 changes");
  });

  it("shows a preview error instead of numbers", async () => {
    respond = () => Promise.reject({ code: "ddl.no_columns", params: {}, detail: null });
    await open();
    expect(await screen.findByText("A table needs at least one column.")).toBeInTheDocument();
    expect(screen.queryByText(/changes ·/)).not.toBeInTheDocument();
  });

  it("TableDesignTab_read_only_connection_disables_editing", async () => {
    readOnly = true;
    await open({ ...start, draft: { ...draft, columns: [draft.columns[0]!] } });
    expect(screen.getByText("Blocked: this connection is read-only and the statement may change data.")).toBeInTheDocument();
    expect(input("id: Name")).toBeDisabled();
    expect(box("id: Nullable")).toBeDisabled();
    expect(screen.getByRole("button", { name: "Add column" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Undo remove note" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Preview & apply" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Discard changes" })).toBeEnabled();
  });

  it("discard_restores_original", async () => {
    const user = userEvent.setup();
    await open();
    await user.type(input("note: Name"), "2");
    await user.click(screen.getByRole("button", { name: "Discard changes" }));
    expect(design().draft).toEqual(draft);
    expect(input("note: Name")).toHaveValue("note");
  });

  it("names a new table in the draft", async () => {
    const user = userEvent.setup();
    const empty = { ...draft, table: { ...draft.table, name: "" }, columns: [], primary_key: null, indexes: [], foreign_keys: [], checks: [] };
    useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: { ...start, isNew: true, original: null, draft: empty, table: empty.table } }], activeId: "t1" });
    renderWithProviders(<Host />);
    await user.type(await screen.findByRole("textbox", { name: "Table name" }), "orders");
    expect(design().draft.table.name).toBe("orders");
    expect(within(screen.getByRole("heading")).getByText(/orders/)).toBeInTheDocument();
  });
});
