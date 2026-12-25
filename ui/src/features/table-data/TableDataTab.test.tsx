import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Tab } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, RowEditInput, TablePage_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { TableDataTab } from "./TableDataTab";

const t = i18n.getFixedT("en");

function connection(environment: "Prod" | "Dev"): ConnectionView_Serialize {
  return {
    config: {
      id: "c1",
      name: "shop-prod",
      kind: "MySql",
      group_id: null,
      environment,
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
}

const table = { database: "shop", schema: null, name: "users" };

function page(readOnlyReason: string | null): TablePage_Serialize {
  const col = (name: string) => ({
    name,
    db_type: "VARCHAR",
    nullable: true,
    is_primary_key: name === "id",
    source_table: table,
    source_column: name,
  });
  return {
    result_id: `page-${pages}`,
    columns: [col("id"), col("tên")],
    rows: [
      [
        { t: "int", v: 1 },
        { t: "text", v: "An" },
      ],
      [
        { t: "int", v: 2 },
        { t: "text_preview", v: { preview: "Bình…", len: 70000 } },
      ],
    ],
    keys: { primary: ["id"], unique_not_null: [] },
    key_columns: readOnlyReason ? [] : ["id"],
    has_more: false,
    read_only_reason: readOnlyReason,
  };
}

let pages: number;
let readOnlyReason: string | null;
let env: "Prod" | "Dev";
let applied: { edits: RowEditInput[]; token: string | null }[];
let released: string[];
/** The filters of the last `open_table_page` / `count_rows` call. */
let pageFilters: unknown;
let countFilters: unknown;
/** The sort of the last `open_table_page` call. */
let pageSort: unknown;
/** Arguments of `copy_rows` calls. */
let copies: Record<string, unknown>[];

function tab(): Tab {
  return { id: "t1", kind: "table", title: "users", connId: "c1", table };
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  pages = 0;
  readOnlyReason = null;
  env = "Prod";
  applied = [];
  released = [];
  copies = [];
  useSessions.getState().reset();
  useSessions.getState().opened({ conn_id: "c1", server: { product: "MySQL", version: "8.0.36" }, via_tunnel: false, warnings: [] });
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [connection(env)];
      case "list_groups":
        return [];
      case "open_table_page":
        pages += 1;
        pageFilters = (a.req as { filters: unknown }).filters;
        pageSort = (a.req as { sort: unknown }).sort;
        return page(readOnlyReason);
      case "release_result":
        released.push(a.resultId as string);
        return null;
      case "count_rows":
        countFilters = a.filters;
        return 1000000;
      case "copy_rows":
        copies.push(a);
        return "INSERT INTO `shop`.`users` (`id`, `tên`) VALUES (1, 'An');";
      case "fetch_cell":
        return { t: "text", v: "Bình đầy đủ" };
      case "preview_edits":
        return ["DELETE FROM `shop`.`users` WHERE `id` = 1"];
      case "apply_edits":
        applied.push({ edits: a.edits as RowEditInput[], token: a.confirmToken as string | null });
        return a.confirmToken === "tok"
          ? { kind: "applied", statements: 1 }
          : {
              kind: "needs_confirmation",
              token: "tok",
              items: [
                {
                  statement_index: 0,
                  sql_preview: "DELETE FROM `shop`.`users` WHERE `id` = 1",
                  reason: { kind: "prod_write" },
                  type_name: null,
                  ddl: null,
                },
              ],
            };
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("TableDataTab", () => {
  it("deletes a row: preview, confirm on Prod with the token, then reloads", async () => {
    const user = userEvent.setup();
    renderWithProviders(<TableDataTab tab={tab()} active />);
    const grid = await screen.findByRole("region", { name: t("table_data.grid_label", { name: "users" }) });
    expect(within(grid).getByRole("cell", { name: "An" })).toBeInTheDocument();
    // A preview shows its start, "…" and the full length.
    expect(within(grid).getByRole("cell", { name: "Bình…… (70000 B)" })).toBeInTheDocument();

    fireEvent.contextMenu(within(grid).getByRole("cell", { name: "An" }));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
    await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));

    const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
    expect(within(dialog).getByText("DELETE FROM `shop`.`users` WHERE `id` = 1")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 1 }) }));
    // Prod: the gate asks first; nothing ran. Cancelling drops the token and goes back to the preview.
    let confirm = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(confirm).toHaveTextContent("shop-prod");
    expect(within(confirm).getByText(t("env.prod"))).toBeInTheDocument();
    expect(confirm).toHaveTextContent(t("safety.confirm.reason.prod_write"));
    // Escape closes only the confirm dialog, not the apply dialog under it.
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(screen.getByRole("dialog", { name: t("edit.apply_title") })).toBeInTheDocument();
    expect(applied).toHaveLength(1);
    await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 1 }) }));
    confirm = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    await user.click(within(confirm).getByRole("button", { name: t("safety.confirm.confirm") }));

    await waitFor(() => expect(applied).toHaveLength(3));
    const edits = [{ kind: "delete", key: [{ column: "id", value: { t: "int", v: 1 } }] }];
    expect(applied).toEqual([
      { edits, token: null },
      { edits, token: null },
      { edits, token: "tok" },
    ]);
    expect(await screen.findByText(t("edit.applied", { count: 1 }))).toBeInTheDocument();
    // Reloaded from the server; the first page's result is released.
    await waitFor(() => expect(pages).toBe(2));
    await waitFor(() => expect(released).toContain("page-1"));
  });

  it("an IN filter sends the comma list to the page and the count alike", async () => {
    const user = userEvent.setup();
    renderWithProviders(<TableDataTab tab={tab()} active />);
    await screen.findByRole("cell", { name: "An" });
    await user.click(screen.getByRole("button", { name: t("table_data.add_filter") }));
    await user.selectOptions(screen.getByRole("combobox", { name: t("table_data.filter_column") }), "tên");
    const op = screen.getByRole("combobox", { name: t("table_data.filter_op") });
    expect(within(op).getByRole("option", { name: "IN (list)" })).toBeInTheDocument();
    expect(within(op).getByRole("option", { name: "NOT IN (list)" })).toBeInTheDocument();
    await user.selectOptions(op, "In");
    const values = screen.getByRole("textbox", { name: t("table_data.filter_values") });
    expect(values).toHaveAccessibleDescription(t("table_data.list_hint"));
    await user.type(values, ' An, "Bình, Minh" ,, O\'Reilly ');
    await user.click(screen.getByRole("button", { name: t("table_data.apply_filters") }));
    const sent = [
      {
        column: "tên",
        op: "In",
        value: null,
        values: [
          { t: "text", v: "An" },
          { t: "text", v: "Bình, Minh" },
          { t: "text", v: "O'Reilly" },
        ],
      },
    ];
    await waitFor(() => expect(pageFilters).toEqual(sent));
    await user.click(screen.getByRole("button", { name: t("table_data.count") }));
    await waitFor(() => expect(countFilters).toEqual(sent));
  });

  it("reads the table again after the connection is closed and reopened", async () => {
    renderWithProviders(<TableDataTab tab={tab()} active />);
    const grid = await screen.findByRole("region", { name: t("table_data.grid_label", { name: "users" }) });
    expect(within(grid).getByRole("cell", { name: "An" })).toBeInTheDocument();
    expect(pages).toBe(1);
    const view = useSessions.getState().open.c1!.view;
    // "Open" on the connection that is already up keeps its pages.
    act(() => useSessions.getState().opened(view));
    expect(pages).toBe(1);
    // Closed: the old page (and its server-side result) is gone.
    act(() => useSessions.getState().closed("c1"));
    await waitFor(() => expect(screen.queryByRole("cell", { name: "An" })).toBeNull());
    // Reopened: a new page is read instead of showing the stale one.
    act(() => useSessions.getState().opened(view));
    await waitFor(() => expect(pages).toBe(2));
    expect(await screen.findByRole("cell", { name: "An" })).toBeInTheDocument();
  });

  it("is read-only with the reason, counts rows on demand and shows a preview in full", async () => {
    readOnlyReason = "edit.missing_key";
    env = "Dev";
    const user = userEvent.setup();
    renderWithProviders(<TableDataTab tab={tab()} active />);
    expect(await screen.findByText(t("edit.read_only", { reason: t("edit.why.edit_missing_key") }))).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t("edit.add_row") })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("table_data.count") }));
    expect(await screen.findByText(t("table_data.counted", { count: 1000000 }))).toBeInTheDocument();

    fireEvent.doubleClick(screen.getByRole("cell", { name: "Bình…… (70000 B)" }));
    const viewer = await screen.findByRole("dialog", { name: t("grid.viewer.title", { column: "tên" }) });
    expect(await within(viewer).findByDisplayValue("Bình đầy đủ")).toBeInTheDocument();
  });

  describe("keyboard shortcuts (Ctrl on this platform)", () => {
    const gridLabel = () => t("table_data.grid_label", { name: "users" });
    const press = (el: Element, init: KeyboardEventInit) => fireEvent.keyDown(el, init);
    const applyButton = (count: number, hidden = false) =>
      screen.getByRole("button", { name: t("edit.apply_n", { count }), hidden });

    it("Ctrl+I adds a row, Ctrl+S applies (or hints), Ctrl+Shift+Z asks then discards, nothing under a dialog", async () => {
      const user = userEvent.setup();
      renderWithProviders(<TableDataTab tab={tab()} active />);
      const grid = await screen.findByRole("region", { name: gridLabel() });

      press(grid, { key: "s", ctrlKey: true });
      expect(await screen.findByText(t("edit.nothing_to_apply"))).toBeInTheDocument();
      expect(screen.queryByRole("dialog")).toBeNull();

      press(grid, { key: "i", ctrlKey: true });
      expect(applyButton(1)).toBeEnabled();

      press(grid, { key: "Z", ctrlKey: true, shiftKey: true });
      const confirm = await screen.findByRole("dialog", { name: t("edit.discard_confirm_title") });
      await user.click(within(confirm).getByRole("button", { name: t("edit.discard") }));
      await waitFor(() => expect(applyButton(0)).toBeDisabled());

      press(grid, { key: "i", ctrlKey: true });
      press(grid, { key: "s", ctrlKey: true });
      await screen.findByRole("dialog", { name: t("edit.apply_title") });
      // Under the dialog the shortcuts do nothing.
      press(grid, { key: "i", ctrlKey: true });
      expect(applyButton(1, true)).toBeInTheDocument();
      await user.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    });

    it("Ctrl+R and F5 refresh the page, but not over pending edits", async () => {
      renderWithProviders(<TableDataTab tab={tab()} active />);
      // The grid is drawn again for every page read: look it up each time.
      const grid = () => screen.findByRole("region", { name: gridLabel() });
      const reload = new KeyboardEvent("keydown", { key: "r", ctrlKey: true, bubbles: true, cancelable: true });
      const first = await grid();
      expect(pages).toBe(1);
      act(() => void first.dispatchEvent(reload));
      expect(reload.defaultPrevented).toBe(true);
      await waitFor(() => expect(pages).toBe(2));
      press(await grid(), { key: "F5" });
      await waitFor(() => expect(pages).toBe(3));

      press(await grid(), { key: "i", ctrlKey: true });
      press(await grid(), { key: "F5" });
      expect(await screen.findByText(t("table_data.pending_first"))).toBeInTheDocument();
      press(await grid(), { key: "r", ctrlKey: true });
      expect(pages).toBe(3);
    });

    it("Ctrl+Delete marks the selected rows deleted and Ctrl+Shift+C copies them as INSERT", async () => {
      const writeText = vi.fn<(text: string) => Promise<void>>(() => Promise.resolve());
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      renderWithProviders(<TableDataTab tab={tab()} active />);
      const grid = await screen.findByRole("region", { name: gridLabel() });
      fireEvent.click(within(grid).getByRole("cell", { name: "An" }), { ctrlKey: true });
      fireEvent.click(within(grid).getByRole("cell", { name: "Bình…… (70000 B)" }), { ctrlKey: true });

      press(grid, { key: "C", ctrlKey: true, shiftKey: true });
      // Rendered by the backend from the page's full values, for this table.
      await waitFor(() => expect(writeText).toHaveBeenCalledOnce());
      expect(copies).toEqual([
        {
          parts: [{ result_id: "page-1", rows: [0, 1], generation: 0 }],
          columns: null,
          format: "Insert",
          header: false,
          target: { kind: "MySql", table },
        },
      ]);
      const sql = writeText.mock.calls[0]![0] as string;
      expect(sql).toContain("INSERT INTO `shop`.`users`");
      expect(sql).toContain("'An'");

      press(grid, { key: "Delete", ctrlKey: true });
      expect(applyButton(2)).toBeEnabled();
      // Backspace is the macOS key: not on this platform.
      press(grid, { key: "Backspace", ctrlKey: true });
      expect(applyButton(2)).toBeEnabled();
    });
  });

  describe("sorting by column headers", () => {
    const header = (name: string) => screen.findByRole("columnheader", { name });
    const sortSelect = () => screen.getByRole("combobox", { name: t("table_data.sort_column") }) as HTMLSelectElement;
    const directionSelect = () => screen.getByRole("combobox", { name: t("table_data.sort_direction") }) as HTMLSelectElement;

    it("a click sorts on the server: ascending, descending, none; the Sort by controls follow", async () => {
      renderWithProviders(<TableDataTab tab={tab()} active />);
      fireEvent.click(await header("tên"));
      await waitFor(() => expect(pageSort).toEqual([{ column: "tên", desc: false }]));
      // The page is read again (from the first row): the controls follow once it is in.
      await waitFor(() => expect(sortSelect().value).toBe("tên"));
      expect(directionSelect().value).toBe("asc");
      fireEvent.click(await header("tên"));
      await waitFor(() => expect(pageSort).toEqual([{ column: "tên", desc: true }]));
      await waitFor(() => expect(directionSelect().value).toBe("desc"));
      fireEvent.click(await header("tên"));
      await waitFor(() => expect(pageSort).toEqual([]));
      await waitFor(() => expect(sortSelect().value).toBe(""));
    });

    it("Shift+click adds a column; the keyboard buttons name the order", async () => {
      renderWithProviders(<TableDataTab tab={tab()} active />);
      fireEvent.click(await header("id"));
      await waitFor(() => expect(pageSort).toEqual([{ column: "id", desc: false }]));
      fireEvent.click(await header("tên"), { shiftKey: true });
      await waitFor(() =>
        expect(pageSort).toEqual([
          { column: "id", desc: false },
          { column: "tên", desc: false },
        ]),
      );
      const toolbar = await screen.findByRole("toolbar", { name: t("grid.sort_columns") });
      expect(
        within(toolbar).getByRole("button", { name: t("grid.sort_by_state", { column: "id", state: `${t("grid.sort_state_asc")} (1)` }) }),
      ).toBeInTheDocument();
      // Keyboard: Enter on a column's button is a click, Shift+Enter a Shift+click.
      const tenButton = async () =>
        within(await screen.findByRole("toolbar", { name: t("grid.sort_columns") })).getByRole("button", {
          name: new RegExp(t("grid.sort_by", { column: "tên" })),
        });
      fireEvent.keyDown(await tenButton(), { key: "Enter", shiftKey: true });
      await waitFor(() =>
        expect(pageSort).toEqual([
          { column: "id", desc: false },
          { column: "tên", desc: true },
        ]),
      );
      // A plain Space on id (ascending): id descending, alone.
      const idButton = within(await screen.findByRole("toolbar", { name: t("grid.sort_columns") })).getByRole("button", {
        name: new RegExp(t("grid.sort_by", { column: "id" })),
      });
      fireEvent.keyDown(idButton, { key: " " });
      await waitFor(() => expect(pageSort).toEqual([{ column: "id", desc: true }]));
    });

    it("the Sort by controls set what the headers show", async () => {
      const user = userEvent.setup();
      renderWithProviders(<TableDataTab tab={tab()} active />);
      await header("id");
      await user.selectOptions(sortSelect(), "id");
      await user.selectOptions(directionSelect(), "desc");
      await user.click(screen.getByRole("button", { name: t("table_data.apply_filters") }));
      await waitFor(() => expect(pageSort).toEqual([{ column: "id", desc: true }]));
      const toolbar = await screen.findByRole("toolbar", { name: t("grid.sort_columns") });
      expect(
        within(toolbar).getByRole("button", { name: t("grid.sort_by_state", { column: "id", state: t("grid.sort_state_desc") }) }),
      ).toBeInTheDocument();
    });

    it("does not sort while edits are pending (the hint says why)", async () => {
      renderWithProviders(<TableDataTab tab={tab()} active />);
      const grid = await screen.findByRole("region", { name: t("table_data.grid_label", { name: "users" }) });
      fireEvent.keyDown(grid, { key: "i", ctrlKey: true });
      await screen.findByRole("button", { name: t("edit.apply_n", { count: 1 }) });
      const before = pages;
      fireEvent.click(await header("tên"));
      fireEvent.keyDown(within(screen.getByRole("toolbar", { name: t("grid.sort_columns") })).getAllByRole("button")[0]!, { key: "Enter" });
      expect(pages).toBe(before);
      const button = within(screen.getByRole("toolbar", { name: t("grid.sort_columns") })).getAllByRole("button")[0]!;
      expect(button).toHaveAttribute("aria-disabled", "true");
      expect(button).toHaveAttribute("title", t("table_data.pending_first"));
    });
  });
});
