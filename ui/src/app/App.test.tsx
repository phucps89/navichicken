import { QueryClient } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { setMacForTests } from "@/lib/shortcuts";
import { useUiStore } from "@/stores/ui";
import { useConnectionsUi } from "@/features/connections/connectionsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { useProfileUi } from "@/features/profile/profileStore";
import type {
  AppInfo,
  AppSettings_Serialize,
  ConnectionView_Serialize,
  ProfileMeta,
  ProfilesView_Serialize,
} from "@/ipc/bindings";
import { App } from "./App";
import { useTabs } from "./tabsStore";

const info: AppInfo = {
  version: "0.1.0",
  os: "macos",
  drivers: [
    { kind: "MySql", display_name: "MySQL", default_port: 3306, paradigm: "sql", capabilities: ["query"] },
    { kind: "Postgres", display_name: "PostgreSQL", default_port: 5432, paradigm: "sql", capabilities: ["query"] },
  ],
};

let settings: AppSettings_Serialize;
let profiles: ProfilesView_Serialize;
let connections: ConnectionView_Serialize[];
let calls: { cmd: string; args: unknown }[];

const work: ProfileMeta = { id: "p1", name: "Work", protection: "os_keychain", created_at: "2026-12-12T00:00:00Z" };
const locked: ProfileMeta = { id: "p2", name: "Secret", protection: "passphrase", created_at: "2026-12-12T00:00:00Z" };

const prodConnection: ConnectionView_Serialize = {
  config: {
    id: "c1",
    name: "orders-prod",
    kind: "MySql",
    group_id: null,
    environment: "Prod",
    read_only: true,
    endpoint: { Tcp: { host: "db", port: 3306 } },
    auth: { username: "app", method: "Password" },
    default_database: null,
    tls: { mode: "VerifyFull", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

function installIpc() {
  mockIPC((cmd, args) => {
    calls.push({ cmd, args });
    switch (cmd) {
      case "get_app_info":
        return info;
      case "get_app_settings":
        return settings;
      case "set_app_settings": {
        const a = args as { language: string | null; theme: AppSettings_Serialize["theme"] };
        settings = { ...settings, language: a.language, theme: a.theme };
        return settings;
      }
      case "list_profiles":
        return profiles;
      case "open_profile": {
        const id = (args as { id: string }).id;
        profiles = { ...profiles, active: id };
        settings = { ...settings, last_profile: id };
        return profiles.profiles.find((p) => p.id === id);
      }
      case "list_connections":
        return connections;
      case "list_groups":
        return [];
      case "load_tabs":
        return [];
      case "save_tabs":
      case "close_editor_session":
        return null;
      case "open_editor_session":
        return "s1";
      case "session_state":
        return { in_transaction: false, manual_tx: false, database: null };
      case "list_databases":
        return ["orders"];
      case "completion_schema":
        return [];
      case "get_ddl_settings":
        return { lock_timeout_secs: 5 };
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
}

const vi = i18n.getFixedT("vi");
const en = i18n.getFixedT("en");

function renderApp() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<App queryClient={client} />);
}

beforeEach(async () => {
  settings = { language: "vi", theme: "system", last_profile: null, profiles: [] };
  profiles = { profiles: [], active: null, os_keychain_available: true };
  connections = [];
  calls = [];
  useUiStore.setState({ settingsOpen: false, quickOpen: false, shortcutsOpen: false });
  useSessions.getState().reset();
  useProfileUi.setState({ dialog: null, openError: null });
  useConnectionsUi.setState({ filter: "", collapsed: {}, form: null, dialog: null });
  await i18n.changeLanguage("en");
  installIpc();
});

describe("App shell", () => {
  it("app_shell_renders_tree_tabs_and_status_bar", async () => {
    renderApp();
    // The saved language (vi) wins over the default.
    expect(await screen.findByRole("button", { name: vi("toolbar.new_query") })).toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: vi("tree.title") })).toBeInTheDocument();
    expect(screen.getByRole("main", { name: vi("tabs.title") })).toBeInTheDocument();
    const status = screen.getByRole("contentinfo");
    expect(within(status).getByText(vi("status.not_connected"))).toBeInTheDocument();
    expect(await within(status).findByText(/0\.1\.0/)).toBeInTheDocument();
    expect(within(status).getByText(vi("language.vi"))).toBeInTheDocument();
  });

  it("switching_language_in_settings_updates_ui_immediately", async () => {
    const user = userEvent.setup();
    renderApp();
    await user.click(await screen.findByRole("button", { name: vi("toolbar.settings") }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: vi("language.en") }));

    // The open dialog and the shell behind it (aria-hidden while modal) switch at once.
    await waitFor(() => expect(within(dialog).getByText(en("settings.title"))).toBeInTheDocument());
    expect(screen.getByRole("button", { name: en("toolbar.new_query"), hidden: true })).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: en("language.en") })).toHaveAttribute("aria-pressed", "true");
    expect(calls).toContainEqual({ cmd: "set_app_settings", args: { language: "en", theme: "system" } });
    expect(i18n.language).toBe("en");
    expect(document.documentElement.lang).toBe("en");
  });

  it("a failed settings save shows the translated error", async () => {
    const user = userEvent.setup();
    renderApp();
    await user.click(await screen.findByRole("button", { name: vi("toolbar.settings") }));
    const dialog = await screen.findByRole("dialog");
    mockIPC((cmd) => {
      if (cmd === "set_app_settings") throw { code: "profile.io", params: {}, detail: "disk full" };
      return cmd === "get_app_info" ? info : settings;
    });
    await user.click(within(dialog).getByRole("button", { name: vi("theme.dark") }));
    const alert = await within(dialog).findByRole("alert");
    expect(alert).toHaveTextContent(vi("errors.profile.io"));
    expect(alert).toHaveTextContent("disk full");
  });

  it("settings that cannot be read show the translated error, not a silently disabled dialog", async () => {
    mockIPC((cmd, args) => {
      if (cmd === "get_app_settings") throw { code: "profile.io", params: {}, detail: "app.json: expected value" };
      calls.push({ cmd, args });
      switch (cmd) {
        case "get_app_info":
          return info;
        case "list_profiles":
          return profiles;
        default:
          return [];
      }
    });
    const user = userEvent.setup();
    renderApp();
    await user.click(await screen.findByRole("button", { name: en("toolbar.settings") }));
    const dialog = await screen.findByRole("dialog");
    const alert = await within(dialog).findByRole("alert");
    expect(alert).toHaveTextContent(en("errors.profile.io"));
    expect(alert).toHaveTextContent("app.json: expected value");
    expect(within(dialog).getByRole("button", { name: en("theme.dark") })).toBeDisabled();
  });
});

describe("Profiles in the shell", () => {
  it("reopens the last keychain profile at start and lists its connections", async () => {
    settings = { ...settings, last_profile: work.id, profiles: [work] };
    profiles = { profiles: [work], active: null, os_keychain_available: true };
    connections = [prodConnection];
    renderApp();

    const tree = await screen.findByRole("tree", { name: vi("tree.title") });
    const row = await within(tree).findByRole("treeitem", { name: /orders-prod/ });
    expect(within(row).getByText(vi("env.prod"))).toHaveClass("bg-red-600");
    expect(screen.getByRole("button", { name: vi("toolbar.profile", { name: "Work" }) })).toBeInTheDocument();
    expect(calls).toContainEqual({ cmd: "open_profile", args: { id: work.id, passphrase: null } });
    expect(screen.getByRole("button", { name: vi("toolbar.new_connection") })).toBeEnabled();
  });

  it("asks for the master password when the last profile is passphrase-protected", async () => {
    settings = { ...settings, last_profile: locked.id, profiles: [locked] };
    profiles = { profiles: [locked], active: null, os_keychain_available: false };
    renderApp();
    const dialog = await screen.findByRole("dialog", { name: vi("profile.unlock.title") });
    expect(within(dialog).getByText(vi("profile.unlock.description", { name: "Secret" }))).toBeInTheDocument();
    expect(calls.some((c) => c.cmd === "open_profile")).toBe(false);
  });

  it("global shortcuts open and close query tabs and open the object finder", async () => {
    profiles = { profiles: [work], active: "p1", os_keychain_available: true };
    connections = [prodConnection];
    useSessions.getState().reset();
    renderApp();
    await screen.findByRole("treeitem", { name: /orders-prod/ });
    useSessions.getState().opened({
      conn_id: "c1",
      server: { product: "MySQL", version: "8.0.36" },
      via_tunnel: false,
      warnings: [],
    });

    const tablist = screen.getByRole("tablist", { name: vi("tabs.title") });
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    const tab = await within(tablist).findByRole("tab", {
      name: vi("tabs.label", { title: vi("tabs.query_title", { n: 1 }), connection: "orders-prod" }),
    });
    expect(tab).toHaveAttribute("aria-selected", "true");
    // The editor bar shows the connection's environment.
    expect(await screen.findByRole("toolbar", { name: vi("editor.toolbar") })).toHaveTextContent(vi("env.prod"));

    fireEvent.keyDown(window, { key: "w", ctrlKey: true });
    await waitFor(() => expect(within(tablist).queryByRole("tab")).toBeNull());

    fireEvent.keyDown(window, { key: "p", ctrlKey: true });
    expect(await screen.findByRole("dialog", { name: vi("quick_open.title") })).toBeInTheDocument();

    // While a dialog is open the shortcuts leave the tabs alone.
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    expect(within(tablist).queryAllByRole("tab", { hidden: true })).toHaveLength(0);
    useUiStore.getState().setQuickOpen(false);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    expect(await within(tablist).findByRole("tab")).toBeInTheDocument();
    useUiStore.getState().setSettingsOpen(true);
    await screen.findByRole("dialog");
    fireEvent.keyDown(window, { key: "w", ctrlKey: true });
    expect(within(tablist).getAllByRole("tab", { hidden: true })).toHaveLength(1);
  });

  it("without a profile the tree offers to create one", async () => {
    renderApp();
    expect(await screen.findByText(vi("tree.no_profile"))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: vi("toolbar.new_connection") })).toBeDisabled();
    expect(calls.some((c) => c.cmd === "list_connections")).toBe(false);
  });

  it("Ctrl+/ opens the keyboard shortcuts with this platform's modifier; also from settings; not under a dialog", async () => {
    const user = userEvent.setup();
    renderApp();
    await screen.findByRole("button", { name: vi("toolbar.settings") });
    setMacForTests(false);
    fireEvent.keyDown(window, { key: "/", ctrlKey: true });
    let dialog = await screen.findByRole("dialog", { name: vi("shortcuts.title") });
    expect(within(dialog).getByRole("heading", { name: vi("shortcuts.area.grid") })).toBeInTheDocument();
    expect(dialog).toHaveTextContent(vi("shortcuts.action.grid_apply"));
    expect(dialog).toHaveTextContent("Ctrl+S");
    expect(dialog).toHaveTextContent("Ctrl+R / F5");
    expect(dialog).not.toHaveTextContent("⌘");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // macOS shows ⌘; reached from the settings dialog.
    setMacForTests(true);
    await user.click(screen.getByRole("button", { name: vi("toolbar.settings") }));
    const settings = await screen.findByRole("dialog");
    // Under a dialog the shortcut does nothing.
    fireEvent.keyDown(window, { key: "/", metaKey: true });
    expect(screen.queryByRole("dialog", { name: vi("shortcuts.title") })).toBeNull();
    await user.click(within(settings).getByRole("button", { name: new RegExp(vi("shortcuts.open")) }));
    dialog = await screen.findByRole("dialog", { name: vi("shortcuts.title") });
    expect(dialog).toHaveTextContent("⌘S");
    expect(dialog).toHaveTextContent("⌘⇧Z");
    setMacForTests(null);
  });
});

describe("New query follows the connection's paradigm", () => {
  const cache: ConnectionView_Serialize = {
    ...prodConnection,
    config: { ...prodConnection.config, id: "r1", name: "cache", kind: "Redis", environment: "Dev", read_only: false },
  };
  const docs: ConnectionView_Serialize = {
    ...prodConnection,
    config: { ...prodConnection.config, id: "m1", name: "docs", kind: "Mongo", environment: "Dev", read_only: false },
  };
  const opened = (id: string) =>
    act(() => useSessions.getState().opened({ conn_id: id, server: { product: "x", version: "1" }, via_tunnel: false, warnings: [] }));
  const newQueryKey = () => fireEvent.keyDown(window, { key: "t", ctrlKey: true });
  const newQueryButton = () => screen.getByRole("button", { name: vi("toolbar.new_query") });
  const kinds = () => useTabs.getState().tabs.map((t) => [t.kind, t.connId]);
  const sqlDrivers = info.drivers;

  beforeEach(async () => {
    info.drivers = [
      { kind: "MySql", display_name: "MySQL", default_port: 3306, paradigm: "sql", capabilities: ["query"] },
      { kind: "Redis", display_name: "Redis", default_port: 6379, paradigm: "key_value", capabilities: [] },
      { kind: "Mongo", display_name: "MongoDB", default_port: 27017, paradigm: "document", capabilities: [] },
    ];
    profiles = { profiles: [work], active: "p1", os_keychain_available: true };
    connections = [prodConnection, cache, docs];
    renderApp();
    await screen.findByRole("treeitem", { name: /orders-prod/ });
    await waitFor(() => expect(useTabs.getState().profileId).toBe("p1"));
  });

  afterEach(() => {
    info.drivers = sqlDrivers;
  });

  it("on a SQL connection it opens a SQL tab, as before", async () => {
    opened("c1");
    await waitFor(() => expect(newQueryButton()).toBeEnabled());
    newQueryKey();
    await waitFor(() => expect(kinds()).toEqual([["sql", "c1"]]));
  });

  it("on a Redis connection it opens (or shows) that connection's Redis tab, never a SQL tab", async () => {
    opened("r1");
    await waitFor(() => expect(newQueryButton()).toBeEnabled());
    newQueryKey();
    await waitFor(() => expect(kinds()).toEqual([["redis", "r1"]]));
    expect(useTabs.getState().tabs[0]).toMatchObject({ redisDb: 0 });
    // Again: the open tab is shown, not a second one.
    newQueryKey();
    expect(kinds()).toEqual([["redis", "r1"]]);
    // From an active db3 tab: that database's tab.
    act(() => {
      useTabs.getState().open({ kind: "redis", title: "db3", connId: "r1", redisDb: 3 });
    });
    const db3 = useTabs.getState().activeId;
    await userEvent.click(newQueryButton());
    expect(useTabs.getState().tabs).toHaveLength(2);
    expect(useTabs.getState().activeId).toBe(db3);
  });

  it("on a MongoDB tab it opens a find query on that tab's collection", async () => {
    opened("m1");
    act(() => {
      useTabs.getState().open({
        kind: "mongo_collection",
        title: "orders",
        connId: "m1",
        database: "shop",
        target: { database: "shop", collection: "orders" },
      });
    });
    newQueryKey();
    await waitFor(() => expect(kinds()).toEqual([["mongo_collection", "m1"], ["mongo_query", "m1"]]));
    expect(useTabs.getState().tabs[1]).toMatchObject({
      target: { database: "shop", collection: "orders" },
      mongoState: { mode: "find" },
      title: vi("tabs.mongo_query_title", { n: 1, collection: "orders" }),
    });
  });

  it("on a MongoDB connection without a collection it falls back to an open SQL connection", async () => {
    opened("c1");
    opened("m1"); // opened last, no Mongo tab: no collection to query
    newQueryKey();
    await waitFor(() => expect(kinds()).toEqual([["sql", "c1"]]));
  });

  it("with no connection it can open a query on, the button is disabled and says why", async () => {
    opened("m1");
    const button = newQueryButton();
    await waitFor(() => expect(button).toBeDisabled());
    expect(button.closest("[title]")).toHaveAttribute("title", vi("toolbar.new_query_unavailable"));
    newQueryKey();
    await new Promise((r) => setTimeout(r, 30));
    expect(useTabs.getState().tabs).toEqual([]);
    // A SQL connection opened: available again.
    opened("c1");
    await waitFor(() => expect(button).toBeEnabled());
  });
});
