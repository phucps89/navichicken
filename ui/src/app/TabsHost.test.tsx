import { mockIPC } from "@tauri-apps/api/mocks";
import { act, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, Environment } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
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

beforeEach(async () => {
  await i18n.changeLanguage("en");
  titles = [];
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
    expect(prodTab.parentElement).toHaveClass("border-red-600");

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
});
