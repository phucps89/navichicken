import { mockIPC } from "@tauri-apps/api/mocks";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, KvOverview } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { useExplorerUi } from "./explorerStore";
import { RedisTree } from "./RedisTree";

const t = i18n.getFixedT("en");

const cache: ConnectionView_Serialize = {
  config: {
    id: "r1",
    name: "cache",
    kind: "Redis",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "cache", port: 6379 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

let overview: KvOverview;
let overviewCalls: number;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useTabs.getState().restore("p1", []);
  useExplorerUi.setState({ expanded: {} });
  overviewCalls = 0;
  overview = {
    mode: "standalone",
    nodes: [{ id: "n1", addr: "cache:6379", primary: true }],
    databases: [
      { index: 0, keys: 12 },
      { index: 1, keys: 0 },
      { index: 3, keys: 1500 },
    ],
    separator: ":",
  };
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "redis_overview":
        expect(args).toEqual({ connId: "r1" });
        overviewCalls++;
        return overview;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("RedisTree", () => {
  it("RedisTree_lists_databases_with_key_counts_and_opens_tab", async () => {
    const user = userEvent.setup();
    renderWithProviders(<RedisTree connection={cache} depth={1} />);
    const group = screen.getByRole("group", { name: t("explorer.objects_of", { name: "cache" }) });
    expect(await within(group).findByRole("treeitem", { name: "db0 (12)" })).toBeInTheDocument();
    expect(within(group).getAllByRole("treeitem").map((el) => el.textContent)).toEqual(["db0 (12)", "db1 (0)", "db3 (1500)"]);

    // Double-click opens the database's Redis tab.
    fireEvent.doubleClick(screen.getByRole("treeitem", { name: "db3 (1500)" }));
    expect(useTabs.getState().tabs).toEqual([
      expect.objectContaining({ kind: "redis", connId: "r1", redisDb: 3, title: t("tabs.redis_title", { db: 3 }) }),
    ]);
    const db3 = useTabs.getState().activeId;

    // Enter opens too; an open database's tab is activated, not opened twice.
    const db0 = screen.getByRole("treeitem", { name: "db0 (12)" });
    db0.focus();
    await user.keyboard("{Enter}");
    expect(useTabs.getState().tabs).toHaveLength(2);
    expect(useTabs.getState().tabs[1]).toMatchObject({ kind: "redis", redisDb: 0 });
    fireEvent.doubleClick(screen.getByRole("treeitem", { name: "db3 (1500)" }));
    expect(useTabs.getState().tabs).toHaveLength(2);
    expect(useTabs.getState().activeId).toBe(db3);

    // The context menu opens and refreshes (the key counts are read again).
    fireEvent.contextMenu(db0);
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.refresh") }));
    await waitFor(() => expect(overviewCalls).toBe(2));
    fireEvent.contextMenu(screen.getByRole("treeitem", { name: "db1 (0)" }));
    await user.click(await screen.findByRole("menuitem", { name: t("explorer.menu.open") }));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ kind: "redis", redisDb: 1 });
  });

  it("a cluster has one database, db0", async () => {
    overview = {
      mode: "cluster",
      nodes: [
        { id: "a", addr: "n1:7000", primary: true },
        { id: "b", addr: "n2:7001", primary: true },
      ],
      databases: [{ index: 0, keys: 99 }],
      separator: ":",
    };
    renderWithProviders(<RedisTree connection={cache} depth={1} />);
    const node = await screen.findByRole("treeitem", { name: "db0 (cluster)" });
    expect(screen.getAllByRole("treeitem")).toHaveLength(1);
    fireEvent.doubleClick(node);
    expect(useTabs.getState().tabs).toEqual([expect.objectContaining({ kind: "redis", connId: "r1", redisDb: 0 })]);
  });

  it("a failed overview is shown in the tree", async () => {
    mockIPC(() => {
      throw { code: "redis.noperm", params: {}, detail: null };
    });
    renderWithProviders(<RedisTree connection={cache} depth={1} />);
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.redis.noperm"));
  });
});
