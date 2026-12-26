import { EditorView } from "@codemirror/view";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, Environment } from "@/ipc/bindings";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { ObjectTree } from "@/features/explorer/ObjectTree";
import { renderWithProviders } from "@/test/render";
import { takePendingFocus } from "@/lib/menuFocus";
import { ACTIVE_TAB_PANEL_XPATH } from "@/test/e2eSelectors";
import { useTabGuards } from "./tabGuards";
import { openQueryTab } from "./tabActions";
import { TabsHost } from "./TabsHost";
import { useTabs } from "./tabsStore";

const t = i18n.getFixedT("en");

function connection(id: string, name: string, environment: Environment): ConnectionView_Serialize {
  return {
    config: {
      id,
      name,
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

let titles: string[];
let saves: unknown[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  titles = [];
  saves = [];
  useSessions.getState().reset();
  useTabs.getState().restore("p1", [
    { id: "t-prod", kind: "sql", title: "Query 1", connId: "c-prod", database: "shop", content: "", cursor: 0 },
    { id: "t-dev", kind: "sql", title: "Query 2", connId: "c-dev", database: "shop", content: "", cursor: 0 },
  ]);
  useTabs.getState().activate("t-prod");
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [connection("c-prod", "shop-prod", "Prod"), connection("c-dev", "shop-dev", "Dev")];
      case "list_groups":
        return [];
      case "list_databases":
        return ["shop"];
      case "save_tabs":
        saves.push(args);
        return null;
      case "plugin:window|set_title":
        titles.push((args as { value: string }).value);
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("TabsHost", () => {
  it("editor_shows_prod_badge_and_window_title", async () => {
    renderWithProviders(<TabsHost />);
    // Only the active tab's editor is visible.
    const bar = await screen.findByRole("toolbar", { name: t("editor.toolbar") });
    await waitFor(() => expect(bar).toHaveTextContent("shop-prod"));
    // The editor header: a red PROD badge and a red border.
    expect(within(bar).getByText(t("env.prod"))).toHaveClass("bg-red-600");
    expect(bar.parentElement).toHaveClass("border-red-600");
    // The tab strip: a red top border on the Prod tab.
    const prodTab = screen.getByRole("tab", { name: t("tabs.label", { title: "Query 1", connection: "shop-prod" }) });
    expect(prodTab.parentElement).toHaveClass("border-t-red-600");

    // The window title says PROD while the Prod tab is active, and no longer after.
    await waitFor(() => expect(titles.at(-1)).toBe(`[PROD] ${t("app.name")}`));
    act(() => useTabs.getState().activate("t-dev"));
    await waitFor(() => expect(titles.at(-1)).toBe(t("app.name")));
    act(() => useTabs.getState().activate("t-prod"));
    await waitFor(() => expect(titles.at(-1)).toBe(`[PROD] ${t("app.name")}`));
    // Closing the last Prod tab restores the plain title.
    act(() => useTabs.getState().close("t-prod"));
    await waitFor(() => expect(titles.at(-1)).toBe(t("app.name")));
  });

  it("the active tab looks different from inactive ones; the environment colour is only the top bar", async () => {
    renderWithProviders(<TabsHost />);
    const prodTab = (await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 1", connection: "shop-prod" }) }))
      .parentElement!;
    const devTab = screen.getByRole("tab", { name: t("tabs.label", { title: "Query 2", connection: "shop-dev" }) }).parentElement!;
    await waitFor(() => expect(devTab).toHaveClass("border-t-green-600/35"));

    // Active (Prod): white, bold, full-strength top bar; no coloured side borders.
    expect(prodTab).toHaveClass("bg-background", "font-semibold", "border-t-red-600");
    expect(prodTab).not.toHaveClass("border-red-600");
    // Inactive (Dev): grey, muted text, faded top bar.
    expect(devTab).toHaveClass("bg-muted", "text-muted-foreground");
    expect(devTab).not.toHaveClass("bg-background", "font-semibold", "border-green-600", "border-t-green-600");

    act(() => useTabs.getState().activate("t-dev"));
    expect(devTab).toHaveClass("bg-background", "font-semibold", "border-t-green-600");
    expect(prodTab).toHaveClass("bg-muted", "border-t-red-600/35");
  });
});

describe("tab context menu", () => {
  it("right-click a tab offers close actions; Close others keeps only that tab", async () => {
    renderWithProviders(<TabsHost />);
    const devTab = await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 2", connection: "shop-dev" }) });
    fireEvent.contextMenu(devTab);
    const menu = await screen.findByRole("menu");
    // Query 2 is the last tab: nothing to its right.
    expect(within(menu).getByRole("menuitem", { name: t("tabs.menu.close_right") })).toHaveAttribute("data-disabled");
    expect(within(menu).getByRole("menuitem", { name: t("tabs.menu.close_left") })).not.toHaveAttribute("data-disabled");
    await userEvent.click(within(menu).getByRole("menuitem", { name: t("tabs.menu.close_others") }));
    expect(useTabs.getState().tabs.map((tab) => tab.id)).toEqual(["t-dev"]);
    expect(useTabs.getState().activeId).toBe("t-dev");
  });

  it("Close all closes every tab", async () => {
    renderWithProviders(<TabsHost />);
    const prodTab = await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 1", connection: "shop-prod" }) });
    fireEvent.contextMenu(prodTab);
    await userEvent.click(await screen.findByRole("menuitem", { name: t("tabs.menu.close_all") }));
    expect(useTabs.getState().tabs).toEqual([]);
    expect(await screen.findByText(t("tabs.empty"))).toBeInTheDocument();
  });
});

describe("closing many tabs", () => {
  const ids = () => useTabs.getState().tabs.map((tab) => tab.id);
  const menuOf = async (title: string, connection: string) => {
    fireEvent.contextMenu(await screen.findByRole("tab", { name: t("tabs.label", { title, connection }) }));
    return screen.findByRole("menu");
  };

  beforeEach(() => {
    useTabGuards.setState({ guards: {} });
    useTabs.getState().open({ id: "t-3", kind: "sql", title: "Query 3", connId: "c-dev", database: "shop", content: "" });
    useTabs.getState().activate("t-prod");
  });

  it("asks once, counting the tabs that would lose work; cancelling or Escape closes nothing", async () => {
    const user = userEvent.setup();
    act(() => useTabs.getState().update("t-dev", { content: "SELECT * FROM orders" }));
    // Query 3 holds an open transaction (its view says so).
    act(() => useTabGuards.getState().publish("t-3", "test", { inTransaction: true }));
    renderWithProviders(<TabsHost />);

    await user.click(within(await menuOf("Query 1", "shop-prod")).getByRole("menuitem", { name: t("tabs.menu.close_others") }));
    let dialog = await screen.findByRole("dialog", { name: t("tabs.close_many.title", { count: 2 }) });
    expect(dialog).toHaveTextContent(t("tabs.close_many.description", { count: 2 }));
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(ids()).toEqual(["t-prod", "t-dev", "t-3"]);

    await user.click(within(await menuOf("Query 1", "shop-prod")).getByRole("menuitem", { name: t("tabs.menu.close_all") }));
    expect(await screen.findByRole("dialog", { name: t("tabs.close_many.title", { count: 3 }) })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(ids()).toEqual(["t-prod", "t-dev", "t-3"]);

    // Close to the right of Query 2: only Query 3 (open transaction) would go.
    await user.click(within(await menuOf("Query 2", "shop-dev")).getByRole("menuitem", { name: t("tabs.menu.close_right") }));
    dialog = await screen.findByRole("dialog", { name: t("tabs.close_many.title", { count: 1 }) });
    expect(dialog).toHaveTextContent(t("tabs.close_many.description", { count: 1 }));
    await user.click(within(dialog).getByRole("button", { name: t("tabs.close_many.confirm") }));
    await waitFor(() => expect(ids()).toEqual(["t-prod", "t-dev"]));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("says when a tab to close holds a saved original definition", async () => {
    const user = userEvent.setup();
    const edit = {
      original: { kind: "View" as const, database: "shop", schema: null, name: "v", parent: null, signature: null },
      kind: "View" as const,
      database: "shop",
      schema: null,
      text: "",
      original_fingerprint: null,
    };
    act(() => {
      useTabs.getState().update("t-dev", { content: "SELECT 1" });
      useTabs.getState().open({
        id: "t-view",
        kind: "object_edit",
        title: "v",
        connId: "c-dev",
        objectEdit: { mode: "edit", edit, recovery: { ddl: "CREATE VIEW v AS SELECT 1", object: "shop.v" } },
      });
      useTabs.getState().activate("t-prod");
    });
    renderWithProviders(<TabsHost />);
    await user.click(within(await menuOf("Query 1", "shop-prod")).getByRole("menuitem", { name: t("tabs.menu.close_all") }));
    let dialog = await screen.findByRole("dialog", { name: t("tabs.close_many.title", { count: 4 }) });
    expect(dialog).toHaveTextContent(t("tabs.close_many.description", { count: 2 }));
    expect(dialog).toHaveTextContent(t("tabs.close_many.recovery", { count: 1 }));
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Without that tab among those closed, nothing is said about it.
    await user.click(within(await menuOf("Query 3", "shop-dev")).getByRole("menuitem", { name: t("tabs.menu.close_left") }));
    dialog = await screen.findByRole("dialog", { name: t("tabs.close_many.title", { count: 2 }) });
    expect(dialog).not.toHaveTextContent(t("tabs.close_many.recovery", { count: 1 }));
  });

  it("closes at once when nothing would be lost", async () => {
    const user = userEvent.setup();
    // Text only in the tab that stays.
    act(() => useTabs.getState().update("t-prod", { content: "SELECT 1" }));
    renderWithProviders(<TabsHost />);
    await user.click(within(await menuOf("Query 1", "shop-prod")).getByRole("menuitem", { name: t("tabs.menu.close_others") }));
    expect(ids()).toEqual(["t-prod"]);
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.click(within(await menuOf("Query 1", "shop-prod")).getByRole("menuitem", { name: t("tabs.menu.close_all") }));
    // The tab with text asks.
    expect(await screen.findByRole("dialog", { name: t("tabs.close_many.title", { count: 1 }) })).toBeInTheDocument();
  });
});

describe("tab drag to reorder", () => {
  // jsdom has no layout: give each tab a 100px-wide box, side by side.
  function layOut() {
    document.querySelectorAll<HTMLElement>("[data-tab-id]").forEach((el, i) => {
      el.getBoundingClientRect = () => ({ left: i * 100, right: i * 100 + 100, width: 100, top: 0, bottom: 32, height: 32, x: i * 100, y: 0, toJSON: () => ({}) });
    });
  }
  const order = () => useTabs.getState().tabs.map((tab) => tab.id);

  beforeEach(() => {
    useTabs.getState().open({ kind: "sql", title: "Query 3", connId: "c-dev", database: "shop", content: "" });
  });

  it("dragging a tab past another's middle moves it there, showing a drop marker meanwhile", async () => {
    renderWithProviders(<TabsHost />);
    const prodTab = (await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 1", connection: "shop-prod" }) })).parentElement!;
    layOut();
    const third = order()[2];
    fireEvent.pointerDown(prodTab, { button: 0, clientX: 50 });
    fireEvent.pointerMove(window, { clientX: 260 }); // past the middle of tab 3 (250)
    expect(prodTab).toHaveClass("opacity-40", "border-dashed");
    expect(screen.getByTestId("tab-drop-marker")).toBeInTheDocument();
    // A floating copy of the tab follows the pointer.
    const ghost = screen.getByTestId("tab-drag-ghost");
    expect(ghost).toHaveTextContent("Query 1");
    expect(ghost.style.left).toBe("272px");
    fireEvent.pointerUp(window, { clientX: 260 });
    expect(order()).toEqual(["t-dev", third, "t-prod"]);
    expect(screen.queryByTestId("tab-drop-marker")).not.toBeInTheDocument();
    expect(screen.queryByTestId("tab-drag-ghost")).not.toBeInTheDocument();
  });

  it("no drop marker where dropping would leave the tab in place", async () => {
    renderWithProviders(<TabsHost />);
    const devTab = (await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 2", connection: "shop-dev" }) })).parentElement!;
    layOut();
    fireEvent.pointerDown(devTab, { button: 0, clientX: 150 });
    fireEvent.pointerMove(window, { clientX: 120 }); // still before its own middle: insertion index 1 = its own slot
    expect(screen.getByTestId("tab-drag-ghost")).toBeInTheDocument();
    expect(screen.queryByTestId("tab-drop-marker")).not.toBeInTheDocument();
    fireEvent.pointerMove(window, { clientX: 20 }); // before tab 0: a real move
    expect(screen.getByTestId("tab-drop-marker")).toBeInTheDocument();
    fireEvent.keyDown(window, { key: "Escape" });
  });

  it("while a tab is held, native drags and text selection are blocked", async () => {
    renderWithProviders(<TabsHost />);
    const devTab = (await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 2", connection: "shop-dev" }) })).parentElement!;
    fireEvent.pointerDown(devTab, { button: 0, clientX: 150 });
    expect(fireEvent(devTab, new Event("dragstart", { bubbles: true, cancelable: true }))).toBe(false);
    expect(fireEvent(devTab, new Event("selectstart", { bubbles: true, cancelable: true }))).toBe(false);
    fireEvent.pointerUp(window, { clientX: 150 });
    expect(fireEvent(devTab, new Event("dragstart", { bubbles: true, cancelable: true }))).toBe(true);
  });

  it("a small wiggle is a click, not a drag; Esc cancels a drag; the close button never starts one", async () => {
    renderWithProviders(<TabsHost />);
    const devTab = (await screen.findByRole("tab", { name: t("tabs.label", { title: "Query 2", connection: "shop-dev" }) })).parentElement!;
    layOut();
    const before = order();

    fireEvent.pointerDown(devTab, { button: 0, clientX: 150 });
    fireEvent.pointerMove(window, { clientX: 152 });
    fireEvent.pointerUp(window, { clientX: 152 });
    expect(order()).toEqual(before);

    fireEvent.pointerDown(devTab, { button: 0, clientX: 150 });
    fireEvent.pointerMove(window, { clientX: 10 });
    fireEvent.keyDown(window, { key: "Escape" });
    fireEvent.pointerUp(window, { clientX: 10 });
    expect(order()).toEqual(before);

    const closeDev = within(devTab).getByRole("button", { name: t("tabs.close", { title: "Query 2" }) });
    fireEvent.pointerDown(closeDev, { button: 0, clientX: 190 });
    fireEvent.pointerMove(window, { clientX: 10 });
    fireEvent.pointerUp(window, { clientX: 10 });
    expect(order()).toEqual(before);
  });
});

describe("Redis and MongoDB tabs", () => {
  const order = () => useTabs.getState().tabs.map((tab) => tab.id);
  function layOut() {
    document.querySelectorAll<HTMLElement>("[data-tab-id]").forEach((el, i) => {
      el.getBoundingClientRect = () => ({ left: i * 100, right: i * 100 + 100, width: 100, top: 0, bottom: 32, height: 32, x: i * 100, y: 0, toJSON: () => ({}) });
    });
  }

  beforeEach(() => {
    useTabs.getState().open({ id: "t-redis", kind: "redis", title: "db0", connId: "c-dev", redisDb: 0 });
    useTabs.getState().open({
      id: "t-coll",
      kind: "mongo_collection",
      title: "orders",
      connId: "c-prod",
      database: "shop",
      target: { database: "shop", collection: "orders" },
    });
  });

  it("can be reordered by dragging and closed from the tab menu", async () => {
    const user = userEvent.setup();
    renderWithProviders(<TabsHost />);
    const redisTab = (await screen.findByRole("tab", { name: t("tabs.label", { title: "db0", connection: "shop-dev" }) })).parentElement!;
    const collTab = screen.getByRole("tab", { name: t("tabs.label", { title: "orders", connection: "shop-prod" }) }).parentElement!;
    // Each shows its kind's icon; the environment colour is its top bar.
    expect(redisTab.querySelector("svg[data-tab-kind]")).toHaveAttribute("data-tab-kind", "redis");
    expect(collTab.querySelector("svg[data-collection-kind]")).toHaveAttribute("data-collection-kind", "collection");
    await waitFor(() => expect(collTab).toHaveClass("border-t-red-600"));
    expect(order()).toEqual(["t-prod", "t-dev", "t-redis", "t-coll"]);

    // Drag the collection tab to the front, the Redis tab to the end.
    layOut();
    fireEvent.pointerDown(collTab, { button: 0, clientX: 350 });
    fireEvent.pointerMove(window, { clientX: 20 });
    expect(screen.getByTestId("tab-drag-ghost")).toHaveTextContent("orders");
    expect(screen.getByTestId("tab-drop-marker")).toBeInTheDocument();
    fireEvent.pointerUp(window, { clientX: 20 });
    expect(order()).toEqual(["t-coll", "t-prod", "t-dev", "t-redis"]);
    layOut();
    fireEvent.pointerDown(redisTab, { button: 0, clientX: 350 });
    fireEvent.pointerMove(window, { clientX: 120 });
    fireEvent.pointerUp(window, { clientX: 120 });
    expect(order()).toEqual(["t-coll", "t-redis", "t-prod", "t-dev"]);

    // Their panels are shown when active.
    await user.click(screen.getByRole("tab", { name: /^db0/ }));
    expect(document.getElementById("tabpanel-t-redis")).toBeVisible();
    expect(within(document.getElementById("tabpanel-t-redis")!).getByRole("tab", { name: t("redis.tab.keys") })).toBeInTheDocument();

    // The tab menu: close to the right of the Redis tab, then close the collection tab.
    fireEvent.contextMenu(screen.getByRole("tab", { name: /^db0/ }));
    await user.click(await screen.findByRole("menuitem", { name: t("tabs.menu.close_right") }));
    expect(order()).toEqual(["t-coll", "t-redis"]);
    fireEvent.contextMenu(screen.getByRole("tab", { name: /^orders/ }));
    await user.click(await screen.findByRole("menuitem", { name: t("tabs.menu.close") }));
    expect(order()).toEqual(["t-redis"]);
    fireEvent.contextMenu(screen.getByRole("tab", { name: /^db0/ }));
    await user.click(await screen.findByRole("menuitem", { name: t("tabs.menu.close_all") }));
    expect(order()).toEqual([]);
  });
});

/** The editor (CodeMirror view) of a tab's panel. */
function editorOf(tabId: string): EditorView {
  const panel = document.getElementById(`tabpanel-${tabId}`)!;
  return EditorView.findFromDOM(panel.querySelector(".cm-editor") as HTMLElement)!;
}

const activeTabId = () => useTabs.getState().activeId!;

/** The elements `xpath` selects in the document, in document order. */
function evaluateAll(xpath: string): Element[] {
  const found = document.evaluate(xpath, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
  return Array.from({ length: found.snapshotLength }, (_, i) => found.snapshotItem(i) as Element);
}

describe("E2E active-tab XPath", () => {
  it("selects only the visible top-level panel, never a force-mounted sub-panel of a hidden tab", async () => {
    // Two Redis tabs, as redis.e2e.ts opens them: Dev first, then Prod (active).
    useTabs.getState().open({ id: "t-redis-dev", kind: "redis", title: "db0", connId: "c-dev", redisDb: 0 });
    useTabs.getState().open({ id: "t-redis-prod", kind: "redis", title: "db0", connId: "c-prod", redisDb: 0 });
    useTabs.getState().activate("t-redis-prod");
    renderWithProviders(<TabsHost />);
    const devPanel = document.getElementById("tabpanel-t-redis-dev")!;
    const prodPanel = document.getElementById("tabpanel-t-redis-prod")!;
    // Both Redis tabs are mounted with their Keys / Console / Server sub-panels (forceMount: never `hidden`).
    await waitFor(() => expect(devPanel.querySelectorAll('[role="tabpanel"]:not([hidden])').length).toBeGreaterThan(0));
    expect(devPanel).not.toBeVisible();

    expect(evaluateAll(ACTIVE_TAB_PANEL_XPATH)).toEqual([prodPanel]);
    // The descendant step this replaces also selects every sub-panel of the hidden tabs, and one of them first.
    const old = evaluateAll("//main//*[@role='tabpanel'][not(@hidden)]");
    expect(old[0]!.closest("main > [role='tabpanel']")).toHaveAttribute("hidden");
    expect(old.some((el) => devPanel.contains(el) && el !== devPanel)).toBe(true);

    act(() => useTabs.getState().activate("t-redis-dev"));
    expect(evaluateAll(ACTIVE_TAB_PANEL_XPATH)).toEqual([devPanel]);
  });
});

describe("editor focus", () => {
  it("a new query tab's editor takes the focus, the cursor after its text", async () => {
    renderWithProviders(<TabsHost />);
    // Restored tabs: the active one is focused once shown.
    await waitFor(() => expect(editorOf("t-prod").hasFocus).toBe(true));

    act(() => {
      openQueryTab(t, "c-dev", "shop", "SELECT * FROM users;");
    });
    const view = editorOf(activeTabId());
    await waitFor(() => expect(view.hasFocus).toBe(true));
    expect(view.state.selection.main.head).toBe("SELECT * FROM users;".length);
    await userEvent.setup().keyboard(" -- more");
    expect(view.state.doc.toString()).toBe("SELECT * FROM users; -- more");
  });

  it("switching to a tab focuses its editor", async () => {
    const user = userEvent.setup();
    renderWithProviders(<TabsHost />);
    await waitFor(() => expect(editorOf("t-prod").hasFocus).toBe(true));
    await user.click(screen.getByRole("tab", { name: /Query 2/ }));
    await waitFor(() => expect(editorOf("t-dev").hasFocus).toBe(true));
  });

  it("never takes the focus from an open dialog (new tab or restore)", async () => {
    renderWithProviders(
      <>
        <Dialog open>
          <DialogContent>
            <DialogTitle>Unrelated</DialogTitle>
            <DialogDescription>Has the focus</DialogDescription>
            <input aria-label="field" autoFocus />
          </DialogContent>
        </Dialog>
        <TabsHost />
      </>,
    );
    const field = screen.getByRole("textbox", { name: "field" });
    await waitFor(() => expect(field).toHaveFocus());
    act(() => {
      openQueryTab(t, "c-dev", "shop");
    });
    await screen.findByRole("tab", { name: /Query 3/, hidden: true });
    act(() => useTabs.getState().restore("p1", [{ id: "t-r", kind: "sql", title: "R", connId: "c-dev", content: "", cursor: 0 }]));
    await new Promise((r) => setTimeout(r, 50));
    expect(field).toHaveFocus();
  });

  it("New query from the explorer's context menu leaves the focus in the editor", async () => {
    const user = userEvent.setup();
    useTabs.getState().restore("p1", []);
    renderWithProviders(
      <>
        <ObjectTree connection={connection("c-dev", "shop-dev", "Dev")} depth={1} />
        <TabsHost />
      </>,
    );
    const db = await screen.findByRole("treeitem", { name: "shop" });
    fireEvent.contextMenu(db);
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.new_query") }));
    const view = editorOf(activeTabId());
    await waitFor(() => expect(view.hasFocus).toBe(true));
    // The menu's close does not hand the focus back to the tree afterwards.
    await new Promise((r) => setTimeout(r, 300));
    expect(view.hasFocus).toBe(true);
  });

  it("a focus request left by a menu is dropped once its tab is no longer shown", async () => {
    renderWithProviders(<TabsHost />);
    await waitFor(() => expect(editorOf("t-prod").hasFocus).toBe(true));
    (document.activeElement as HTMLElement).blur();
    const menu = document.createElement("div");
    menu.setAttribute("role", "menu");
    document.body.append(menu);
    try {
      let id = "";
      act(() => {
        id = openQueryTab(t, "c-dev", "shop");
      });
      const view = editorOf(id);
      expect(view.hasFocus).toBe(false);
      // The tab is hidden before the menu closes (nothing else asks for the focus).
      act(() => useTabs.setState({ activeId: null }));
      menu.remove();
      const event = new Event("focusScope.autoFocusOnUnmount", { cancelable: true });
      act(() => takePendingFocus(event));
      expect(view.hasFocus).toBe(false);
      // The menu returns the focus to its trigger as usual.
      expect(event.defaultPrevented).toBe(false);
    } finally {
      menu.remove();
    }
  });
});

describe("unreadable saved tabs", () => {
  it("says how many could not be restored", () => {
    useTabs.getState().restore("p1", [], ["a", "b"]);
    renderWithProviders(<TabsHost />);
    expect(screen.getByRole("status")).toHaveTextContent(t("tabs.unreadable", { count: 2 }));
  });

  it("discards them only once confirmed, and saves without their ids", async () => {
    const user = userEvent.setup();
    useTabs.getState().restore("p1", [], ["a", "b"]);
    renderWithProviders(<TabsHost />);
    const discard = () => user.click(screen.getByRole("button", { name: t("tabs.discard_unreadable.action") }));
    const title = { name: t("tabs.discard_unreadable.title", { count: 2 }) };

    await discard();
    await user.click(within(await screen.findByRole("dialog", title)).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(useTabs.getState().unreadable).toEqual(["a", "b"]);
    expect(saves).toEqual([]);

    await discard();
    await user.click(
      within(await screen.findByRole("dialog", title)).getByRole("button", { name: t("tabs.discard_unreadable.confirm") }),
    );
    await waitFor(() => expect(saves).toEqual([{ tabs: [], keep: [] }]));
    expect(screen.queryByRole("status")).toBeNull();
  });
});
