import { mockIPC } from "@tauri-apps/api/mocks";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, Group_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ConnectionTree } from "./ConnectionTree";
import { useConnectionsUi } from "./connectionsStore";
import { useSessions } from "./sessionStore";

const t = i18n.getFixedT("en");

const prod: Group_Serialize = { id: "g1", name: "Production", parent_id: null, sort: 0 };
const conn: ConnectionView_Serialize = {
  config: {
    id: "c1",
    name: "orders",
    kind: "Postgres",
    group_id: null,
    environment: "Staging",
    read_only: false,
    endpoint: { Tcp: { host: "db", port: 5432 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

let calls: { cmd: string; args: Record<string, unknown> }[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  useConnectionsUi.setState({ filter: "", collapsed: {}, form: null, dialog: null });
  useSessions.getState().reset();
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [conn];
      case "list_groups":
        return [prod];
      case "save_connection":
        return conn;
      case "open_connection":
        return { conn_id: "c1", server: { product: "PostgreSQL", version: "16.4" }, via_tunnel: false, warnings: [] };
      case "close_connection":
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

/** A minimal DataTransfer: jsdom has none. */
function dataTransfer() {
  const data = new Map<string, string>();
  return {
    get types() {
      return [...data.keys()];
    },
    setData: (k: string, v: string) => void data.set(k, v),
    getData: (k: string) => data.get(k) ?? "",
    dropEffect: "none",
    effectAllowed: "all",
  };
}

describe("ConnectionTree", () => {
  it("dragging a connection onto a group moves it there and keeps its secrets", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    expect(within(row).getByText(t("env.staging"))).toHaveClass("bg-orange-500");
    const group = screen.getByText("Production");

    const dt = dataTransfer();
    fireEvent.dragStart(row, { dataTransfer: dt });
    fireEvent.dragOver(group, { dataTransfer: dt });
    fireEvent.drop(group, { dataTransfer: dt });

    await waitFor(() => expect(calls.some((c) => c.cmd === "save_connection")).toBe(true));
    const input = calls.find((c) => c.cmd === "save_connection")!.args.input as {
      config: { group_id: string | null };
      secrets: Record<string, unknown>;
    };
    expect(input.config.group_id).toBe("g1");
    expect(input.secrets).toEqual({});
  });

  it("the quick filter hides connections that do not match", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    await screen.findByRole("treeitem", { name: /orders/ });
    await user.type(screen.getByLabelText(t("tree.filter_placeholder")), "nothing-like-this");
    expect(screen.queryByRole("treeitem", { name: /orders/ })).not.toBeInTheDocument();
    expect(screen.getByText(t("tree.no_match"))).toBeInTheDocument();
  });

  it("the context menu edits a connection", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.contextMenu(row);
    await user.click(await screen.findByRole("menuitem", { name: t("tree.menu.edit") }));
    expect(useConnectionsUi.getState().form).toEqual({ mode: "edit", connection: conn });
    expect(screen.queryByRole("menuitem", { name: t("tree.menu.edit") })).not.toBeInTheDocument();
  });

  it("double-click opens the connection (not the edit form); on an open one it only expands", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.doubleClick(row);
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(useConnectionsUi.getState().form).toBeNull();
    expect(await within(row).findByRole("img", { name: t("tree.connected") })).toHaveClass("bg-green-500");
    // Opening expands it; collapsed again, a double-click expands it without reopening.
    await waitFor(() => expect(row).toHaveAttribute("aria-expanded", "true"));
    fireEvent.click(within(row).getByRole("button", { name: t("explorer.collapse") }));
    expect(row).toHaveAttribute("aria-expanded", "false");
    fireEvent.doubleClick(row);
    expect(row).toHaveAttribute("aria-expanded", "true");
    expect(calls.filter((c) => c.cmd === "open_connection")).toHaveLength(1);
    expect(useConnectionsUi.getState().form).toBeNull();
  });

  it("a connection row shows the database icon and a letter badge for its driver", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    expect(row.querySelector("svg[data-kind]")).toHaveAttribute("data-kind", "Database");
    const badge = row.querySelector("[data-driver]")!;
    expect(badge).toHaveAttribute("data-driver", "Postgres");
    expect(badge).toHaveAttribute("aria-hidden", "true");
    expect(badge).toHaveTextContent(t("tree.driver_short.Postgres"));
  });

  it("F5 on an open connection reads its databases again", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.doubleClick(row);
    const listed = () => calls.filter((c) => c.cmd === "list_databases").length;
    await waitFor(() => expect(listed()).toBe(1));
    fireEvent.keyDown(row, { key: "F5" });
    await waitFor(() => expect(listed()).toBe(2));
    fireEvent.keyDown(row, { key: "r", ctrlKey: true });
    await waitFor(() => expect(listed()).toBe(3));
  });

  it("double-click on a connection whose tunnel is down opens it again", async () => {
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    act(() => {
      useSessions.getState().opened({ conn_id: "c1", server: { product: "PostgreSQL", version: "16.4" }, via_tunnel: true, warnings: [] });
      useSessions.getState().applyStatus({
        conn_id: "c1",
        status: { state: "down", error: { code: "ssh.timeout", params: {}, detail: null } },
      });
    });
    fireEvent.doubleClick(row);
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(useConnectionsUi.getState().form).toBeNull();
  });

  it("Open in the context menu opens the connection, then offers Close", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    fireEvent.contextMenu(row);
    await user.click(await screen.findByRole("menuitem", { name: t("tree.menu.open") }));
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(await within(row).findByRole("img", { name: t("tree.connected") })).toHaveClass("bg-green-500");
    expect(useSessions.getState().active).toBe("c1");

    fireEvent.contextMenu(row);
    await user.click(await screen.findByRole("menuitem", { name: t("tree.menu.close") }));
    await waitFor(() => expect(calls).toContainEqual({ cmd: "close_connection", args: { id: "c1" } }));
    await waitFor(() => expect(within(row).queryByRole("img", { name: t("tree.connected") })).not.toBeInTheDocument());
    expect(useSessions.getState().active).toBe(null);
  });

  it("a connection whose tunnel went down offers Open again", async () => {
    const user = userEvent.setup();
    useSessions
      .getState()
      .opened({ conn_id: "c1", server: { product: "PostgreSQL", version: "16" }, via_tunnel: true, warnings: [] });
    useSessions.getState().applyStatus({
      conn_id: "c1",
      status: { state: "down", error: { code: "ssh.connect_failed", params: {}, detail: null } },
    });
    renderWithProviders(<ConnectionTree />);
    const row = await screen.findByRole("treeitem", { name: /orders/ });
    expect(within(row).getByRole("img", { name: t("status.down") })).toHaveClass("bg-destructive");
    fireEvent.contextMenu(row);
    expect(await screen.findByRole("menuitem", { name: t("tree.menu.close") })).toBeInTheDocument();
    await user.click(screen.getByRole("menuitem", { name: t("tree.menu.reopen") }));
    await waitFor(() => expect(calls).toContainEqual({ cmd: "open_connection", args: { id: "c1" } }));
    expect(await within(row).findByRole("img", { name: t("tree.connected") })).toBeInTheDocument();
  });
});
