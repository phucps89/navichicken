import { QueryClientProvider } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { I18nextProvider } from "react-i18next";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { ResultView } from "./ResultView";
import type { IpcValue } from "@/ipc/bindings";
import { ResultPanel } from "./ResultPanel";
import type { ResultSet, RunState } from "./runModel";

const t = i18n.getFixedT("en");

const table = { database: "shop", schema: null, name: "users" };

const col = (name: string) => ({
  name,
  db_type: "VARCHAR",
  nullable: true,
  is_primary_key: name === "id",
  source_table: table,
  source_column: name,
});

const result: ResultSet = {
  n: 1,
  statement: 1,
  view: {
    kind: "rows",
    result_id: "r1",
    columns: [col("id"), col("tên")],
    source_columns: ["id", "tên"],
    first_page: [
      [
        { t: "int", v: 1 },
        { t: "text", v: "An" },
      ],
    ],
    total_buffered: 1,
    has_more: false,
    truncated: false,
    elapsed_ms: 3,
    editable_table: table,
    key_columns: ["id"],
    read_only_reason: null,
    from_only: false,
  },
};

let applied: number;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  applied = 0;
  mockIPC((cmd) => {
    switch (cmd) {
      case "list_connections":
        return [];
      case "preview_edits":
        return ["DELETE FROM `shop`.`users` WHERE `id` = 1"];
      case "apply_edits":
        applied += 1;
        return { kind: "applied", statements: 1 };
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("ResultView", () => {
  it("stops editing after an apply until the query is run again", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ResultView result={result} connId="c1" kind="MySql" readOnly={false} />);
    expect(screen.getByRole("button", { name: t("edit.add_row") })).toBeInTheDocument();

    fireEvent.contextMenu(await screen.findByRole("cell", { name: "An" }));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
    await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));
    const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
    await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 1 }) }));
    await waitFor(() => expect(applied).toBe(1));

    // The buffered rows no longer match the table: editing them could revert
    // or misdirect changes, so the grid is read-only with a hint.
    expect(await screen.findByText(t("edit.applied_rerun", { count: 1 }))).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t("edit.add_row") })).not.toBeInTheDocument();
    fireEvent.contextMenu(screen.getByRole("cell", { name: "An" }));
    expect(screen.queryByRole("menuitem", { name: t("grid.delete_row") })).not.toBeInTheDocument();
  });

  it("a new run of the query is editable again", async () => {
    const user = userEvent.setup();
    const { rerender, client } = renderWithProviders(
      <ResultView key="r1" result={result} connId="c1" kind="MySql" readOnly={false} />,
    );
    fireEvent.contextMenu(await screen.findByRole("cell", { name: "An" }));
    await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
    await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));
    const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
    await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 1 }) }));
    expect(await screen.findByText(t("edit.applied_rerun", { count: 1 }))).toBeInTheDocument();
    // How ResultPanel renders a new run's result: keyed by its id.
    const rerun = { ...result, view: { ...result.view, result_id: "r2" } };
    rerender(
      <QueryClientProvider client={client}>
        <I18nextProvider i18n={i18n}>
          <ResultView key="r2" result={rerun} connId="c1" kind="MySql" readOnly={false} />
        </I18nextProvider>
      </QueryClientProvider>,
    );
    expect(await screen.findByRole("button", { name: t("edit.add_row") })).toBeInTheDocument();
  });

  it("a date/time cell opens the viewer with the date picker; the picked text becomes the change", async () => {
    const user = userEvent.setup();
    const dated: ResultSet = {
      ...result,
      view: {
        ...result.view,
        columns: [col("id"), { ...col("at"), db_type: "DATETIME" }],
        source_columns: ["id", "at"],
        first_page: [
          [
            { t: "int", v: 1 },
            { t: "date_time", v: "2024-02-29T13:14:15.500" },
          ],
        ],
      },
    };
    renderWithProviders(<ResultView result={dated} connId="c1" kind="MySql" readOnly={false} />);
    fireEvent.doubleClick(await screen.findByRole("cell", { name: "2024-02-29T13:14:15.500" }));
    const viewer = await screen.findByRole("dialog", { name: t("grid.viewer.title", { column: "at" }) });
    expect(within(viewer).getByRole("textbox", { name: t("grid.viewer.value") })).toHaveValue("2024-02-29T13:14:15.500");
    await user.click(within(viewer).getByRole("button", { name: t("temporal.pick") }));
    await user.click(await screen.findByRole("button", { name: /February 1st, 2024/ }));
    await user.click(screen.getByRole("button", { name: t("temporal.use") }));
    expect(within(viewer).getByRole("textbox", { name: t("grid.viewer.value") })).toHaveValue("2024-02-01 13:14:15.500");
    await user.click(within(viewer).getByRole("button", { name: t("grid.viewer.apply") }));
    expect(await screen.findByRole("button", { name: t("edit.apply_n", { count: 1 }) })).toBeEnabled();
    expect(screen.getByRole("cell", { name: "2024-02-01 13:14:15.500" })).toBeInTheDocument();
  });

  describe("pending edits and read-only after an apply survive switching result tabs", () => {
    const rowsOf: ResultSet = {
      ...result,
      view: {
        ...result.view,
        result_id: "r-edit",
        columns: [col("id"), { ...col("at"), db_type: "DATETIME" }],
        source_columns: ["id", "at"],
        first_page: [
          [
            { t: "int", v: 1 },
            { t: "date_time", v: "2024-02-29T13:14:15" },
          ],
          [
            { t: "int", v: 2 },
            { t: "date_time", v: "2024-03-01T00:00:00" },
          ],
        ],
        total_buffered: 2,
      },
    };
    const state: RunState = { running: false, results: [rowsOf], messages: [], confirm: null };
    let previewed: unknown[];

    beforeEach(() => {
      previewed = [];
      mockIPC((cmd, args) => {
        switch (cmd) {
          case "list_connections":
            return [];
          case "preview_edits":
            previewed.push((args as Record<string, unknown>).edits);
            return ["-- 1", "-- 2", "-- 3"];
          case "apply_edits":
            applied += 1;
            return { kind: "applied", statements: 3 };
          default:
            throw { code: "test.unknown_command", params: {}, detail: cmd };
        }
      });
    });

    const panel = () => renderWithProviders(<ResultPanel state={state} connId="c1" kind="MySql" readOnly={false} onInsert={() => undefined} />);
    const switchAwayAndBack = async (user: ReturnType<typeof userEvent.setup>) => {
      await user.click(screen.getByRole("tab", { name: t("results.messages") }));
      expect(screen.queryByRole("region", { name: t("results.result_n", { n: 1 }) })).toBeNull();
      await user.click(screen.getByRole("tab", { name: t("results.result_n", { n: 1 }) }));
    };

    it("edited cells, added and deleted rows are kept and can still be applied", async () => {
      const user = userEvent.setup();
      panel();
      // Edit id 1's time (in the viewer), delete id 2, add a row.
      fireEvent.doubleClick(await screen.findByRole("cell", { name: "2024-02-29T13:14:15" }));
      const viewer = await screen.findByRole("dialog", { name: t("grid.viewer.title", { column: "at" }) });
      const box = within(viewer).getByRole("textbox", { name: t("grid.viewer.value") });
      await user.clear(box);
      await user.type(box, "2025-01-02 03:04:05");
      await user.click(within(viewer).getByRole("button", { name: t("grid.viewer.apply") }));
      fireEvent.contextMenu(screen.getByRole("cell", { name: "2024-03-01T00:00:00" }));
      await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
      await user.click(screen.getByRole("button", { name: t("edit.add_row") }));
      expect(screen.getByRole("button", { name: t("edit.apply_n", { count: 3 }) })).toBeEnabled();

      await switchAwayAndBack(user);
      expect(screen.getByRole("button", { name: t("edit.apply_n", { count: 3 }) })).toBeEnabled();
      expect(screen.getByRole("cell", { name: "2025-01-02 03:04:05" })).toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 3 }) }));
      const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
      await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 3 }) }));
      await waitFor(() => expect(applied).toBe(1));
      const sent = JSON.stringify(previewed[0]);
      expect(sent).toContain('"kind":"delete","key":[{"column":"id","value":{"t":"int","v":2}}]');
      expect(sent).toContain('"kind":"update","key":[{"column":"id","value":{"t":"int","v":1}}]');
      expect(sent).toContain("2025-01-02 03:04:05");
      expect(sent).toContain('"kind":"insert"');
    });

    it("after an apply the result stays read-only, with its message, when shown again", async () => {
      const user = userEvent.setup();
      panel();
      fireEvent.contextMenu(await screen.findByRole("cell", { name: "2024-03-01T00:00:00" }));
      await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
      await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));
      const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
      await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 3 }) }));
      expect(await screen.findByText(t("edit.applied_rerun", { count: 3 }))).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: t("edit.add_row") })).toBeNull();

      await switchAwayAndBack(user);
      expect(screen.getByText(t("edit.applied_rerun", { count: 3 }))).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: t("edit.add_row") })).toBeNull();
      fireEvent.contextMenu(screen.getByRole("cell", { name: "2024-02-29T13:14:15" }));
      expect(screen.queryByRole("menuitem", { name: t("grid.delete_row") })).not.toBeInTheDocument();
    });

    it("the message after an apply follows the language when shown again", async () => {
      const user = userEvent.setup();
      panel();
      fireEvent.contextMenu(await screen.findByRole("cell", { name: "2024-03-01T00:00:00" }));
      await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
      await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));
      const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
      await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 3 }) }));
      expect(await screen.findByText(t("edit.applied_rerun", { count: 3 }))).toBeInTheDocument();
      await user.click(screen.getByRole("tab", { name: t("results.messages") }));
      await act(() => i18n.changeLanguage("vi"));
      const vi = i18n.getFixedT("vi");
      await user.click(screen.getByRole("tab", { name: vi("results.result_n", { n: 1 }) }));
      expect(screen.getByText(vi("edit.applied_rerun", { count: 3 }))).toBeInTheDocument();
    });

    describe("an apply still running when the tab is left", () => {
      let finish: ((outcome: unknown) => void) | null;
      let fail: ((error: unknown) => void) | null;

      beforeEach(() => {
        finish = null;
        fail = null;
        mockIPC((cmd, args) => {
          switch (cmd) {
            case "list_connections":
              return [];
            case "preview_edits":
              previewed.push((args as Record<string, unknown>).edits);
              return ["-- 1"];
            case "apply_edits":
              applied += 1;
              return new Promise((resolve, reject) => {
                finish = resolve;
                fail = reject;
              });
            default:
              throw { code: "test.unknown_command", params: {}, detail: cmd };
          }
        });
      });

      // The apply dialog is modal: leave the tab the way a pointer cannot
      // (Radix tabs switch on mouse down; this bypasses the dialog's overlay).
      const showTab = (name: string) => fireEvent.mouseDown(screen.getByRole("tab", { name, hidden: true }), { button: 0 });
      const startApply = async (user: ReturnType<typeof userEvent.setup>) => {
        fireEvent.contextMenu(await screen.findByRole("cell", { name: "2024-03-01T00:00:00" }));
        await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
        await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));
        const dialog = await screen.findByRole("dialog", { name: t("edit.apply_title") });
        await user.click(within(dialog).getByRole("button", { name: t("edit.apply", { count: 1 }) }));
        await waitFor(() => expect(finish).not.toBeNull());
        showTab(t("results.messages"));
        await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      };

      it("its success lands in the kept state: read-only with the message, no pending edits", async () => {
        const user = userEvent.setup();
        panel();
        await startApply(user);
        act(() => finish!({ kind: "applied", statements: 1 }));
        showTab(t("results.result_n", { n: 1 }));
        expect(await screen.findByText(t("edit.applied_rerun", { count: 1 }))).toBeInTheDocument();
        expect(screen.queryByRole("button", { name: t("edit.add_row") })).toBeNull();
        expect(screen.queryByRole("button", { name: /Apply \(/ })).toBeNull();
        expect(screen.getByRole("cell", { name: "2024-03-01T00:00:00" })).toBeInTheDocument();
        expect(applied).toBe(1);
      });

      it("a view shown again while it runs cannot apply a second time, then shows its outcome", async () => {
        const user = userEvent.setup();
        panel();
        await startApply(user);
        showTab(t("results.result_n", { n: 1 }));
        expect(await screen.findByText(t("edit.applying"))).toBeInTheDocument();
        expect(screen.queryByRole("button", { name: t("edit.apply_n", { count: 1 }) })).toBeNull();
        expect(screen.queryByRole("button", { name: t("edit.add_row") })).toBeNull();
        // The apply shortcut does nothing either.
        fireEvent.keyDown(screen.getByRole("region", { name: t("results.result_n", { n: 1 }) }), { key: "s", ctrlKey: true });
        expect(screen.queryByRole("dialog")).toBeNull();

        act(() => finish!({ kind: "applied", statements: 1 }));
        expect(await screen.findByText(t("edit.applied_rerun", { count: 1 }))).toBeInTheDocument();
        expect(screen.queryByRole("button", { name: t("edit.add_row") })).toBeNull();
        expect(applied).toBe(1);
      });

      it("its failure is shown on return, with the edits still pending", async () => {
        const user = userEvent.setup();
        panel();
        await startApply(user);
        act(() => fail!({ code: "edit.affected_rows_mismatch", params: { statement: 1, expected: 1, actual: 0 }, detail: null }));
        showTab(t("results.result_n", { n: 1 }));
        expect(await screen.findByRole("alert")).toHaveTextContent(
          t("errors.edit.affected_rows_mismatch", { statement: 1, expected: 1, actual: 0 }),
        );
        expect(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) })).toBeEnabled();
      });
    });
  });

  describe("sorting by column headers", () => {
    const two: ResultSet = {
      ...result,
      view: {
        ...result.view,
        result_id: "r-sort",
        first_page: [
          [
            { t: "int", v: 1 },
            { t: "text", v: "Bình" },
          ],
          [
            { t: "int", v: 2 },
            { t: "text", v: "an" },
          ],
        ],
        total_buffered: 2,
        truncated: true,
      },
    };
    let sortCalls: { resultId: string; sorts: unknown }[];
    let edits: unknown[];

    beforeEach(() => {
      sortCalls = [];
      edits = [];
      mockIPC((cmd, args) => {
        const a = args as Record<string, unknown>;
        switch (cmd) {
          case "list_connections":
            return [];
          case "sort_result": {
            sortCalls.push({ resultId: a.resultId as string, sorts: a.sorts });
            const rows = two.view.first_page;
            const sorted = (a.sorts as unknown[]).length === 0 ? rows : [rows[1]!, rows[0]!];
            return { first_page: sorted, total_buffered: 2, truncated: true, generation: sortCalls.length };
          }
          case "preview_edits":
            edits.push(a.edits);
            return ["UPDATE `shop`.`users` SET `tên` = 'x' WHERE `id` = 2"];
          default:
            throw { code: "test.unknown_command", params: {}, detail: cmd };
        }
      });
    });

    const rowTexts = () =>
      screen
        .getAllByRole("row")
        .slice(1)
        .map((r) => within(r).getAllByRole("cell").map((c) => c.textContent).join(""));

    it("sorts the whole buffer on the backend and shows the rows in the new order", async () => {
      renderWithProviders(<ResultView result={two} connId="c1" kind="MySql" readOnly={false} />);
      expect(rowTexts()).toEqual(["1Bình", "2an"]);
      fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
      await waitFor(() => expect(rowTexts()).toEqual(["2an", "1Bình"]));
      expect(sortCalls).toEqual([{ resultId: "r-sort", sorts: [{ column: 1, desc: false }] }]);
      // Cut off at the buffer cap: only the loaded rows were sorted.
      expect(screen.getByText(new RegExp(t("results.sorted_loaded_only", { count: 2 })))).toBeInTheDocument();

      // Shift+click adds the id column as the second key.
      fireEvent.click(screen.getByRole("columnheader", { name: "id" }), { shiftKey: true });
      await waitFor(() => expect(sortCalls).toHaveLength(2));
      expect(sortCalls[1]!.sorts).toEqual([
        { column: 1, desc: false },
        { column: 0, desc: false },
      ]);
    });

    it("clicks while a sort runs are queued: rows and header end on the last click", async () => {
      // Each sort_result answers only when the test says so.
      const pending: { sorts: { column: number; desc: boolean }[]; resolve: () => void }[] = [];
      const rows = two.view.first_page;
      mockIPC((cmd, args) => {
        const a = args as Record<string, unknown>;
        if (cmd === "list_connections") return [];
        if (cmd !== "sort_result") throw { code: "test.unknown_command", params: {}, detail: cmd };
        const sorts = a.sorts as { column: number; desc: boolean }[];
        return new Promise((resolve) => {
          // Sorted by id descending or by tên ascending: id 2 first.
          const first = sorts.length > 0 && (sorts[0]!.column === 1) !== sorts[0]!.desc ? [rows[1]!, rows[0]!] : rows;
          pending.push({ sorts, resolve: () => resolve({ first_page: first, total_buffered: 2, truncated: false, generation: pending.length }) });
        });
      });
      const sortState = (column: string, state: string) =>
        screen.queryByRole("button", { name: t("grid.sort_by_state", { column, state }) });
      renderWithProviders(<ResultView result={two} connId="c1" kind="MySql" readOnly={false} />);

      // A double click on tên: ascending, then descending (not ascending twice).
      fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
      fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
      // Then id while those run.
      fireEvent.click(screen.getByRole("columnheader", { name: "id" }));
      await waitFor(() => expect(pending).toHaveLength(1));
      expect(pending[0]!.sorts).toEqual([{ column: 1, desc: false }]);

      // The first sort returns: the latest wanted sort (id) is sent next, the
      // stale answer is not shown.
      act(() => pending[0]!.resolve());
      await waitFor(() => expect(pending).toHaveLength(2));
      expect(pending[1]!.sorts).toEqual([{ column: 0, desc: false }]);
      expect(rowTexts()).toEqual(["1Bình", "2an"]);
      expect(sortState("tên", t("grid.sort_state_asc"))).toBeNull();

      act(() => pending[1]!.resolve());
      await waitFor(() => expect(sortState("id", t("grid.sort_state_asc"))).not.toBeNull());
      expect(rowTexts()).toEqual(["1Bình", "2an"]);
      expect(pending).toHaveLength(2);

      // Two clicks on id while idle-then-running: descending, then none.
      fireEvent.click(screen.getByRole("columnheader", { name: "id" }));
      fireEvent.click(screen.getByRole("columnheader", { name: "id" }));
      await waitFor(() => expect(pending).toHaveLength(3));
      expect(pending[2]!.sorts).toEqual([{ column: 0, desc: true }]);
      act(() => pending[2]!.resolve());
      await waitFor(() => expect(pending).toHaveLength(4));
      expect(pending[3]!.sorts).toEqual([]);
      act(() => pending[3]!.resolve());
      await waitFor(() => expect(sortState("id", t("grid.sort_state_desc"))).toBeNull());
      expect(screen.getByRole("button", { name: t("grid.sort_by", { column: "id" }) })).toBeInTheDocument();
      expect(rowTexts()).toEqual(["1Bình", "2an"]);
    });

    it("a copy or cell open while a sort is pending never reads the new order's rows", async () => {
      const user = userEvent.setup();
      const writeText = vi.fn<(text: string) => Promise<void>>(() => Promise.resolve());
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      // id 1 holds a long text (a preview in the grid), id 2 a short one.
      const long: IpcValue = { t: "text_preview", v: { preview: "Bình…", len: 70000 } };
      const shown: IpcValue[][] = [
        [{ t: "int", v: 1 }, long],
        [
          { t: "int", v: 2 },
          { t: "text", v: "an" },
        ],
      ];
      const full = new Map([
        [1, "Bình đầy đủ"],
        [2, "an"],
      ]);
      // The backend: a sort sets its order (and generation) at once, but
      // answers only when the test says so, like a long sort.
      let backend = { generation: 0, rows: shown };
      let answer: (() => void) | null = null;
      const asked: { cmd: string; generation: unknown }[] = [];
      const reordered = { code: "run.result_reordered", params: {}, detail: null };
      const idOf = (row: number) => (backend.rows[row]![0] as { v: number }).v;
      mockIPC((cmd, args) => {
        const a = args as Record<string, unknown>;
        switch (cmd) {
          case "list_connections":
            return [];
          case "sort_result": {
            backend = { generation: backend.generation + 1, rows: [shown[1]!, shown[0]!] };
            const sorted = { first_page: backend.rows, total_buffered: 2, truncated: false, generation: backend.generation };
            return new Promise((resolve) => (answer = () => resolve(sorted)));
          }
          case "copy_rows": {
            const [part] = a.parts as { rows: number[]; generation: number }[];
            asked.push({ cmd, generation: part!.generation });
            if (part!.generation !== backend.generation) throw reordered;
            return part!.rows.map(idOf).join(",");
          }
          case "fetch_cell":
            asked.push({ cmd, generation: a.generation });
            if (a.generation !== backend.generation) throw reordered;
            return { t: "text", v: full.get(idOf(a.row as number)) };
          default:
            throw { code: "test.unknown_command", params: {}, detail: cmd };
        }
      });
      const view = { ...two, view: { ...two.view, first_page: shown, truncated: false } };
      renderWithProviders(<ResultView result={view} connId="c1" kind="MySql" readOnly={false} />);
      const previewCell = "Bình…… (70000 B)";
      expect(rowTexts()).toEqual(["1" + previewCell, "2an"]);

      // Sorted on the backend (id 2 first), the grid still shows id 1 first.
      fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
      await waitFor(() => expect(answer).not.toBeNull());
      expect(rowTexts()).toEqual(["1" + previewCell, "2an"]);

      // Copying the row shown first (id 1) must not copy id 2: refused, with a message.
      fireEvent.contextMenu(screen.getByRole("cell", { name: previewCell }));
      await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_range_csv") }));
      expect(await screen.findByText(t("errors.run.result_reordered"))).toBeInTheDocument();
      expect(writeText).not.toHaveBeenCalled();

      // Opening id 1's long text must not show id 2's.
      fireEvent.doubleClick(screen.getByRole("cell", { name: previewCell }));
      const viewer = await screen.findByRole("dialog", { name: t("grid.viewer.title", { column: "tên" }) });
      expect(await within(viewer).findByText(t("errors.run.result_reordered"))).toBeInTheDocument();
      expect(within(viewer).queryByDisplayValue("an")).toBeNull();
      expect(asked).toEqual([
        { cmd: "copy_rows", generation: 0 },
        { cmd: "fetch_cell", generation: 0 },
      ]);
      await user.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

      // The new order lands: actions now name it and read the rows shown.
      act(() => answer!());
      await waitFor(() => expect(rowTexts()).toEqual(["2an", "1" + previewCell]));
      fireEvent.contextMenu(screen.getByRole("cell", { name: previewCell }));
      await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_range_csv") }));
      await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("1"));
      fireEvent.doubleClick(screen.getByRole("cell", { name: previewCell }));
      const reopened = await screen.findByRole("dialog", { name: t("grid.viewer.title", { column: "tên" }) });
      expect(await within(reopened).findByDisplayValue("Bình đầy đủ")).toBeInTheDocument();
      expect(asked.slice(2)).toEqual([
        { cmd: "copy_rows", generation: 1 },
        { cmd: "fetch_cell", generation: 1 },
      ]);
    });

    describe("after switching result tabs away and back", () => {
      // The backend: sort_result sets the order and its generation at once;
      // copy_rows refuses another generation, like the real one.
      let backend: { generation: number; rows: IpcValue[][] };
      let answers: (() => void)[];
      let copied: { rows: number[]; generation: number }[];
      const rows = two.view.first_page;
      const state: RunState = { running: false, results: [{ ...two, view: { ...two.view, truncated: false } }], messages: [], confirm: null };

      beforeEach(() => {
        backend = { generation: 0, rows };
        answers = [];
        copied = [];
        mockIPC((cmd, args) => {
          const a = args as Record<string, unknown>;
          switch (cmd) {
            case "list_connections":
              return [];
            case "sort_result": {
              const sorts = a.sorts as unknown[];
              backend = { generation: backend.generation + 1, rows: sorts.length === 0 ? rows : [rows[1]!, rows[0]!] };
              const answer = { first_page: backend.rows, total_buffered: 2, truncated: false, generation: backend.generation };
              return new Promise((resolve) => answers.push(() => resolve(answer)));
            }
            case "copy_rows": {
              const [part] = a.parts as { rows: number[]; generation: number }[];
              copied.push(part!);
              if (part!.generation !== backend.generation) throw { code: "run.result_reordered", params: {}, detail: null };
              return part!.rows.map((r) => (backend.rows[r]![0] as { v: number }).v).join(",");
            }
            default:
              throw { code: "test.unknown_command", params: {}, detail: cmd };
          }
        });
      });

      const panel = () => renderWithProviders(<ResultPanel state={state} connId="c1" kind="MySql" readOnly={false} onInsert={() => undefined} />);
      const switchAwayAndBack = async (user: ReturnType<typeof userEvent.setup>) => {
        await user.click(screen.getByRole("tab", { name: t("results.messages") }));
        expect(screen.queryByRole("columnheader", { name: "tên" })).toBeNull();
        await user.click(screen.getByRole("tab", { name: t("results.result_n", { n: 1 }) }));
      };
      const sortedAsc = () => screen.queryByRole("button", { name: t("grid.sort_by_state", { column: "tên", state: t("grid.sort_state_asc") }) });

      it("the sorted rows, header and copies come back as the backend holds them", async () => {
        const user = userEvent.setup();
        const writeText = vi.fn<(text: string) => Promise<void>>(() => Promise.resolve());
        panel();
        fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
        act(() => answers[0]!());
        await waitFor(() => expect(rowTexts()).toEqual(["2an", "1Bình"]));

        await switchAwayAndBack(user);
        expect(rowTexts()).toEqual(["2an", "1Bình"]);
        expect(sortedAsc()).not.toBeNull();
        Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
        fireEvent.contextMenu(screen.getByRole("cell", { name: "an" }));
        await user.click(await screen.findByRole("menuitem", { name: t("grid.copy_range_csv") }));
        await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("2"));
        expect(copied.at(-1)).toMatchObject({ rows: [0], generation: 1 });

        // The next click goes on from that sort (ascending, then descending).
        fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
        await waitFor(() => expect(answers).toHaveLength(2));
        act(() => answers[1]!());
        await waitFor(() => expect(sortedAsc()).toBeNull());
        expect(screen.getByRole("button", { name: t("grid.sort_by_state", { column: "tên", state: t("grid.sort_state_desc") }) })).toBeInTheDocument();
      });

      it("a sort still running when the tab was left is shown once it lands, there or back", async () => {
        const user = userEvent.setup();
        panel();
        // Lands while the tab is away: shown on return.
        fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
        await waitFor(() => expect(answers).toHaveLength(1));
        await user.click(screen.getByRole("tab", { name: t("results.messages") }));
        act(() => answers[0]!());
        await user.click(screen.getByRole("tab", { name: t("results.result_n", { n: 1 }) }));
        await waitFor(() => expect(rowTexts()).toEqual(["2an", "1Bình"]));
        expect(sortedAsc()).not.toBeNull();

        // Lands after the return (descending; the mock's order ignores direction).
        fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
        await waitFor(() => expect(answers).toHaveLength(2));
        await switchAwayAndBack(user);
        expect(sortedAsc()).not.toBeNull();
        act(() => answers[1]!());
        await waitFor(() => expect(sortedAsc()).toBeNull());
        expect(screen.getByRole("button", { name: t("grid.sort_by_state", { column: "tên", state: t("grid.sort_state_desc") }) })).toBeInTheDocument();
        expect(rowTexts()).toEqual(["2an", "1Bình"]);
      });
    });

    it("an edit after sorting addresses the row shown (its key); no sorting while edits are pending", async () => {
      const user = userEvent.setup();
      renderWithProviders(<ResultView result={two} connId="c1" kind="MySql" readOnly={false} />);
      fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
      await waitFor(() => expect(rowTexts()).toEqual(["2an", "1Bình"]));

      // Row 0 is now id 2: deleting it sends id 2's key.
      fireEvent.contextMenu(screen.getByRole("cell", { name: "an" }));
      await user.click(await screen.findByRole("menuitem", { name: t("grid.delete_row") }));
      // Pending edits: headers do not sort.
      fireEvent.click(screen.getByRole("columnheader", { name: "tên" }));
      expect(sortCalls).toHaveLength(1);
      await user.click(screen.getByRole("button", { name: t("edit.apply_n", { count: 1 }) }));
      await waitFor(() => expect(edits).toHaveLength(1));
      expect(JSON.stringify(edits[0])).toContain('{"t":"int","v":2}');
      expect(JSON.stringify(edits[0])).not.toContain('{"t":"int","v":1}');
    });
  });
});
