import { mockIPC } from "@tauri-apps/api/mocks";
import { act, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import { useSessions } from "@/features/connections/sessionStore";
import { useTabs } from "./tabsStore";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { StatusBar } from "./StatusBar";

const t = i18n.getFixedT("en");

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useSessions.getState().reset();
  useTabs.getState().restore("p1", []);
  mockIPC((cmd) => {
    switch (cmd) {
      case "get_app_info":
        return { version: "0.1.0", os: "macos", drivers: [] };
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [
          { config: { id: "c1", name: "orders", environment: "Prod" } },
          { config: { id: "c2", name: "orders-dev", environment: "Dev" } },
        ];
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("StatusBar", () => {
  it("shows the active connection's product and version", async () => {
    renderWithProviders(<StatusBar />);
    expect(screen.getByText(t("status.not_connected"))).toBeInTheDocument();
    useSessions.getState().opened({
      conn_id: "c1",
      server: { product: "MySQL", version: "8.0.36" },
      via_tunnel: true,
      warnings: [{ code: "tls.prefer_plaintext_fallback", params: {}, detail: null }],
    });
    expect(await screen.findByText("MySQL 8.0.36")).toBeInTheDocument();
    expect(await screen.findByText("orders")).toBeInTheDocument();
    // Prod: a red badge and a red top border.
    expect(screen.getByText(t("env.prod"))).toHaveClass("bg-red-600");
    expect(screen.getByRole("contentinfo")).toHaveClass("border-red-600");
    expect(screen.getByText(t("status.via_ssh"))).toBeInTheDocument();
    expect(screen.getByText(t("status.warnings", { count: 1 }))).toHaveAttribute(
      "title",
      t("errors.tls.prefer_plaintext_fallback"),
    );

    useSessions.getState().applyStatus({ conn_id: "c1", status: { state: "reconnecting" } });
    expect(await screen.findByText(t("status.reconnecting"))).toBeInTheDocument();
    useSessions.getState().applyStatus({ conn_id: "c1", status: { state: "closed" } });
    expect(await screen.findByText(t("status.not_connected"))).toBeInTheDocument();
  });

  it("shows the active tab's connection when it is open", async () => {
    const open = (conn_id: string) =>
      useSessions.getState().opened({ conn_id, server: { product: "MySQL", version: "8.0.36" }, via_tunnel: false, warnings: [] });
    open("c1");
    open("c2");
    renderWithProviders(<StatusBar />);
    // No tab: the connection opened last.
    expect(await screen.findByText("orders-dev")).toBeInTheDocument();
    expect(screen.getByRole("contentinfo")).toHaveClass("border-green-600");
    act(() => {
      useTabs.getState().open({ kind: "sql", title: "Query 1", connId: "c1", database: null, content: "", cursor: 0 });
    });
    expect(await screen.findByText("orders")).toBeInTheDocument();
    expect(screen.queryByText("orders-dev")).toBeNull();
    expect(screen.getByRole("contentinfo")).toHaveClass("border-red-600");
  });
});
