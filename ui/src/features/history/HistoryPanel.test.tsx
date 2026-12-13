import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { HistoryEntry_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { HistoryPanel } from "./HistoryPanel";

const t = i18n.getFixedT("en");

function entry(id: number, sql: string, ok = true): HistoryEntry_Serialize {
  return {
    id,
    connection_id: "c1",
    database: "shop",
    sql,
    executed_at: "2026-12-12T10:00:00Z",
    duration_ms: 12,
    ok,
    rows: ok ? 3 : null,
    language: "sql",
  };
}

let entries: HistoryEntry_Serialize[];
let searches: { text: string; limit: number; language: unknown }[];
let cleared: number;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  entries = [entry(2, "SELECT * FROM orders WHERE note = 'phở 🍜'"), entry(1, "DELETE FROM users", false)];
  searches = [];
  cleared = 0;
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [];
      case "search_history": {
        const text = a.text as string;
        searches.push({ text, limit: a.limit as number, language: a.language });
        return entries.filter((e) => e.sql.toLowerCase().includes(text.toLowerCase()));
      }
      case "clear_history":
        cleared += 1;
        entries = [];
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("HistoryPanel", () => {
  it("history_panel_search_and_insert", async () => {
    const user = userEvent.setup();
    const onInsert = vi.fn();
    renderWithProviders(<HistoryPanel onInsert={onInsert} />);

    expect(await screen.findByText(/FROM orders/)).toBeInTheDocument();
    expect(screen.getByText(/DELETE FROM users/)).toBeInTheDocument();
    // The SQL editor's panel lists SQL history only (not Redis or Mongo lines).
    expect(searches[0]).toMatchObject({ text: "", language: "sql" });

    await user.type(screen.getByRole("searchbox", { name: t("history.search") }), "ORDERS");
    await waitFor(() => expect(screen.queryByText(/DELETE FROM users/)).toBeNull());
    expect(searches.at(-1)).toMatchObject({ text: "ORDERS", language: "sql" });

    // Clicking an entry hands its SQL over to be inserted; it never runs anything.
    await user.click(screen.getByRole("button", { name: /FROM orders/ }));
    expect(onInsert).toHaveBeenCalledExactlyOnceWith("SELECT * FROM orders WHERE note = 'phở 🍜'");
  });

  it("clears the whole history only after confirmation", async () => {
    const user = userEvent.setup();
    renderWithProviders(<HistoryPanel onInsert={vi.fn()} />);
    await screen.findByText(/FROM orders/);

    await user.click(screen.getByRole("button", { name: t("history.clear") }));
    const dialog = await screen.findByRole("dialog", { name: t("history.clear_title") });
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(cleared).toBe(0);

    await user.click(screen.getByRole("button", { name: t("history.clear") }));
    const again = await screen.findByRole("dialog", { name: t("history.clear_title") });
    await user.click(within(again).getByRole("button", { name: t("history.clear") }));
    await waitFor(() => expect(cleared).toBe(1));
    expect(await screen.findByText(t("history.empty"))).toBeInTheDocument();
  });
});
