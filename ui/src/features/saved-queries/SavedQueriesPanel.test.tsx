import { mockIPC } from "@tauri-apps/api/mocks";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { SavedQuery_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ConnectionSavedQueries, SavedQueryDialogs, UnboundSavedQueries } from "./SavedQueriesPanel";

const t = i18n.getFixedT("en");

const bound: SavedQuery_Serialize = {
  id: "q-1",
  name: "Đơn hàng",
  connection_id: "c1",
  database: "crm",
  sql: "SELECT * FROM orders",
  updated_at: "2026-12-12T10:00:00Z",
};
const free: SavedQuery_Serialize = { ...bound, id: "q-2", name: "Chung", connection_id: null, database: null, sql: "SELECT 2" };

let queries: SavedQuery_Serialize[];
let saved: SavedQuery_Serialize[];
let deleted: string[];

function Tree() {
  return (
    <div>
      <ConnectionSavedQueries connId="c1" depth={0} />
      <UnboundSavedQueries />
      <SavedQueryDialogs />
    </div>
  );
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  queries = [bound, free];
  saved = [];
  deleted = [];
  useTabs.getState().restore("p1", []);
  useSessions.getState().reset();
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [{ config: { id: "c1", name: "shop-dev", default_database: "shop" } }];
      case "list_saved_queries":
        return queries;
      case "save_query": {
        const q = a.query as SavedQuery_Serialize;
        saved.push(q);
        queries = queries.map((x) => (x.id === q.id ? q : x));
        return null;
      }
      case "delete_saved_query":
        deleted.push(a.id as string);
        queries = queries.filter((x) => x.id !== a.id);
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("saved queries in the tree", () => {
  it("double-click opens a new tab with the text on the bound connection", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.title")));
    await user.dblClick(await screen.findByText("Đơn hàng"));
    expect(useTabs.getState().tabs).toMatchObject([
      { kind: "sql", title: "Đơn hàng", connId: "c1", database: "crm", content: "SELECT * FROM orders", savedQueryId: "q-1" },
    ]);
    // Opening it again shows the tab that already holds it.
    await user.dblClick(screen.getByText("Đơn hàng"));
    expect(useTabs.getState().tabs).toHaveLength(1);

    // Queries bound to no connection sit in their own folder.
    await user.click(screen.getByText(t("saved.unbound")));
    expect(screen.getByText("Chung")).toBeInTheDocument();
  });

  it("renames a query from the context menu", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.title")));
    fireEvent.contextMenu(await screen.findByText("Đơn hàng"));
    await user.click(await screen.findByRole("menuitem", { name: t("saved.menu.rename") }));
    const dialog = await screen.findByRole("dialog", { name: t("saved.rename_title") });
    const input = within(dialog).getByRole("textbox", { name: t("saved.name") });
    expect(input).toHaveValue("Đơn hàng");
    await user.clear(input);
    await user.type(input, "Đơn mới");
    await user.click(within(dialog).getByRole("button", { name: t("common.save") }));
    await waitFor(() => expect(saved).toHaveLength(1));
    expect(saved[0]).toMatchObject({ id: "q-1", name: "Đơn mới", sql: "SELECT * FROM orders" });
    expect(await screen.findByText("Đơn mới")).toBeInTheDocument();
  });

  it("deletes only after confirmation", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Tree />);
    await user.click(await screen.findByText(t("saved.title")));
    fireEvent.contextMenu(await screen.findByText("Đơn hàng"));
    await user.click(await screen.findByRole("menuitem", { name: t("saved.menu.delete") }));
    let dialog = await screen.findByRole("dialog", { name: t("saved.delete_title") });
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(deleted).toEqual([]);

    fireEvent.contextMenu(screen.getByText("Đơn hàng"));
    await user.click(await screen.findByRole("menuitem", { name: t("saved.menu.delete") }));
    dialog = await screen.findByRole("dialog", { name: t("saved.delete_title") });
    await user.click(within(dialog).getByRole("button", { name: t("common.delete") }));
    await waitFor(() => expect(deleted).toEqual(["q-1"]));
    await waitFor(() => expect(screen.queryByText("Đơn hàng")).toBeNull());
  });
});
