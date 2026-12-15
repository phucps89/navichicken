import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi as vitest } from "vitest";
import { act } from "react";
import { useConnectionsUi } from "@/features/connections/connectionsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, ImportSession_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ImportDialog } from "./ImportDialog";

const t = i18n.getFixedT("en");

const tunnel: ConnectionView_Serialize = {
  config: {
    id: "c3",
    name: "via bastion",
    kind: "MySql",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "db", port: 3306 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: {
      host: "bastion",
      port: 22,
      username: "ops",
      auth: { PrivateKeyFile: { path: "/Users/an/.ssh/id_ed25519" } },
      keepalive_secs: 30,
    },
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

const session: ImportSession_Serialize = {
  token: "tok-1",
  profile_name: "Team",
  preview: {
    items: [
      { connection_id: "c1", name: "orders", conflict: true, missing_ssh_key_path: null },
      { connection_id: "c2", name: "billing", conflict: true, missing_ssh_key_path: null },
      { connection_id: "c3", name: "via bastion", conflict: false, missing_ssh_key_path: "/Users/an/.ssh/id_ed25519" },
    ],
  },
};

let calls: { cmd: string; args: Record<string, unknown> }[];
/** The `closed` list of the next `apply_import` reply. */
let closedByImport: string[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  closedByImport = [];
  useConnectionsUi.setState({ form: null });
  useSessions.getState().reset();
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_profiles":
        return {
          profiles: [{ id: "p1", name: "Mine", protection: "os_keychain", created_at: "2026-12-12T00:00:00Z" }],
          active: "p1",
          os_keychain_available: true,
        };
      case "list_connections":
        return [tunnel];
      case "plugin:dialog|open":
        return "/home/me/Team.ncprofile";
      case "read_import":
        return session;
      case "apply_import":
        return { report: { imported: 1, skipped: 0, overwritten: 1, copied: 1 }, closed: closedByImport };
      case "discard_import":
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("ImportDialog", () => {
  it("import_dialog_apply_all_resolution", async () => {
    const user = userEvent.setup();
    const onOpenChange = vitest.fn();
    const { client } = renderWithProviders(<ImportDialog open onOpenChange={onOpenChange} />);

    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await screen.findByText("/home/me/Team.ncprofile");
    const open = calls.find((c) => c.cmd === "plugin:dialog|open")!;
    expect(open.args).toMatchObject({ options: { filters: [{ extensions: ["ncprofile"] }] } });
    const pass = screen.getByLabelText(t("transfer.import.passphrase"));
    await user.type(pass, "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));

    // Preview: conflicts get a resolution (Skip by default); a missing key path is flagged.
    const table = await screen.findByRole("table");
    expect(calls).toContainEqual({
      cmd: "read_import",
      args: { path: "/home/me/Team.ncprofile", passphrase: "correct horse battery" },
    });
    // The read mutation no longer holds the passphrase.
    await waitFor(() =>
      expect(JSON.stringify(client.getMutationCache().getAll().map((m) => m.state.variables))).not.toContain(
        "correct horse battery",
      ),
    );
    const orders = screen.getByRole("combobox", { name: t("transfer.import.resolution_for", { name: "orders" }) });
    const billing = screen.getByRole("combobox", { name: t("transfer.import.resolution_for", { name: "billing" }) });
    expect(orders).toHaveValue("skip");
    expect(billing).toHaveValue("skip");
    expect(
      screen.queryByRole("combobox", { name: t("transfer.import.resolution_for", { name: "via bastion" }) }),
    ).not.toBeInTheDocument();
    const bastionRow = within(table).getByText("via bastion").closest("tr")!;
    expect(within(bastionRow).getByText(/\/Users\/an\/\.ssh\/id_ed25519/)).toBeInTheDocument();
    expect(within(bastionRow).getByText(t("transfer.import.missing_key"), { exact: false })).toBeInTheDocument();

    // Apply to all, then change one row.
    await user.selectOptions(screen.getByRole("combobox", { name: t("transfer.import.apply_all_label") }), "overwrite");
    await user.click(screen.getByRole("button", { name: t("transfer.import.apply_all") }));
    expect(orders).toHaveValue("overwrite");
    expect(billing).toHaveValue("overwrite");
    await user.selectOptions(billing, "copy");

    expect(screen.getByRole("radio", { name: t("transfer.import.target_current", { name: "Mine" }) })).toBeChecked();
    await user.click(screen.getByRole("button", { name: t("transfer.import.submit") }));

    await screen.findByText(t("transfer.import.report.overwritten", { count: 1 }));
    expect(calls).toContainEqual({
      cmd: "apply_import",
      args: { token: "tok-1", target: { kind: "current" }, resolutions: { c1: "overwrite", c2: "copy" } },
    });
    // The passphrase field is gone and the read mutation forgot its arguments.
    expect(screen.queryByLabelText(t("transfer.import.passphrase"))).not.toBeInTheDocument();

    // The connection whose key file is missing can be fixed in its form.
    await user.click(await screen.findByRole("button", { name: t("transfer.import.choose_key", { name: "via bastion" }) }));
    expect(useConnectionsUi.getState().form).toEqual({ mode: "edit", connection: tunnel });
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("an open connection whose safety settings the import changed is shown closed, and the report says why", async () => {
    closedByImport = ["c1"];
    const server = { product: "Redis", version: "7.2" };
    act(() => {
      useSessions.getState().opened({ conn_id: "c1", server, via_tunnel: false, warnings: [] });
      useSessions.getState().opened({ conn_id: "c2", server, via_tunnel: false, warnings: [] });
    });
    const user = userEvent.setup();
    renderWithProviders(<ImportDialog open onOpenChange={() => undefined} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await screen.findByText("/home/me/Team.ncprofile");
    await user.type(screen.getByLabelText(t("transfer.import.passphrase")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));
    await screen.findByRole("table");
    await user.selectOptions(screen.getByRole("combobox", { name: t("transfer.import.apply_all_label") }), "overwrite");
    await user.click(screen.getByRole("button", { name: t("transfer.import.apply_all") }));
    await user.click(screen.getByRole("button", { name: t("transfer.import.submit") }));

    await screen.findByText(t("transfer.import.report.closed", { count: 1 }));
    const sessions = useSessions.getState();
    expect(sessions.open.c1).toBeUndefined();
    expect(sessions.closedBecause.c1).toBe("settings_changed");
    // Overwritten without a safety change: still open.
    expect(sessions.open.c2).toBeDefined();
    expect(sessions.closedBecause.c2).toBeUndefined();
  });

  it("the report has no closed line when the import closed nothing", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ImportDialog open onOpenChange={() => undefined} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await screen.findByText("/home/me/Team.ncprofile");
    await user.type(screen.getByLabelText(t("transfer.import.passphrase")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));
    await screen.findByRole("table");
    await user.click(screen.getByRole("button", { name: t("transfer.import.submit") }));
    await screen.findByText(t("transfer.import.report.title"));
    expect(screen.queryByText(t("transfer.import.report.closed", { count: 0 }))).not.toBeInTheDocument();
    expect(useSessions.getState().closedBecause).toEqual({});
  });

  it("imports into a new profile with its own protection", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ImportDialog open onOpenChange={vitest.fn()} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await user.type(await screen.findByLabelText(t("transfer.import.passphrase")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));
    await screen.findByRole("table");

    await user.click(screen.getByRole("radio", { name: t("transfer.import.target_new") }));
    // Nothing can conflict in a new profile.
    expect(screen.queryByRole("combobox", { name: t("transfer.import.resolution_for", { name: "orders" }) })).toBeNull();
    const name = screen.getByLabelText(t("transfer.import.new_name"));
    expect(name).toHaveValue("Team");
    await user.clear(name);
    await user.type(name, "Team copy");
    await user.click(screen.getByRole("radio", { name: t("profile.create.protection_passphrase") }));
    await user.type(screen.getByLabelText(t("profile.create.passphrase")), "master pass");
    await user.type(screen.getByLabelText(t("profile.create.passphrase_confirm")), "master pass");
    await user.click(screen.getByRole("button", { name: t("transfer.import.submit") }));

    await screen.findByText(t("transfer.import.report.imported", { count: 1 }));
    expect(calls).toContainEqual({
      cmd: "apply_import",
      args: {
        token: "tok-1",
        target: { kind: "new_profile", name: "Team copy", protection: { kind: "passphrase", passphrase: "master pass" } },
        resolutions: {},
      },
    });
  });

  it("an expired session sends the user back to reading the file", async () => {
    const user = userEvent.setup();
    mockIPC((cmd, args) => {
      calls.push({ cmd, args: args as Record<string, unknown> });
      if (cmd === "list_profiles")
        return {
          profiles: [{ id: "p1", name: "Mine", protection: "os_keychain", created_at: "2026-12-12T00:00:00Z" }],
          active: "p1",
          os_keychain_available: true,
        };
      if (cmd === "list_connections") return [];
      if (cmd === "plugin:dialog|open") return "/home/me/Team.ncprofile";
      if (cmd === "read_import") return session;
      if (cmd === "apply_import") throw { code: "profile.import.session_expired", params: {}, detail: null };
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    });
    renderWithProviders(<ImportDialog open onOpenChange={vitest.fn()} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await user.type(await screen.findByLabelText(t("transfer.import.passphrase")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));
    await screen.findByRole("table");
    await user.click(screen.getByRole("button", { name: t("transfer.import.submit") }));

    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.profile.import.session_expired"));
    expect(screen.getByLabelText(t("transfer.import.passphrase"))).toHaveValue("");
    expect(screen.getByText("/home/me/Team.ncprofile")).toBeInTheDocument();
  });

  it("closing the dialog discards a read file that was not imported", async () => {
    const user = userEvent.setup();
    const { rerender } = renderWithProviders(<ImportDialog open onOpenChange={vitest.fn()} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await user.type(await screen.findByLabelText(t("transfer.import.passphrase")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));
    await screen.findByRole("table");
    expect(calls.some((c) => c.cmd === "discard_import")).toBe(false);

    rerender(<ImportDialog open={false} onOpenChange={vitest.fn()} />);
    await waitFor(() => expect(calls).toContainEqual({ cmd: "discard_import", args: { token: "tok-1" } }));
  });

  it("an applied import is not discarded on close", async () => {
    const user = userEvent.setup();
    const { rerender } = renderWithProviders(<ImportDialog open onOpenChange={vitest.fn()} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    await user.type(await screen.findByLabelText(t("transfer.import.passphrase")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));
    await screen.findByRole("table");
    await user.click(screen.getByRole("button", { name: t("transfer.import.submit") }));
    await screen.findByText(t("transfer.import.report.title"));
    rerender(<ImportDialog open={false} onOpenChange={vitest.fn()} />);
    await new Promise((r) => setTimeout(r, 20));
    expect(calls.some((c) => c.cmd === "discard_import")).toBe(false);
  });

  it("shows a failing file dialog", async () => {
    mockIPC((cmd) => {
      if (cmd === "list_profiles") return { profiles: [], active: null, os_keychain_available: true };
      if (cmd === "plugin:dialog|open") throw "dialog plugin unavailable";
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    });
    const user = userEvent.setup();
    renderWithProviders(<ImportDialog open onOpenChange={vitest.fn()} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(t("transfer.dialog_failed"));
    expect(alert).toHaveTextContent("dialog plugin unavailable");
    expect(screen.getByText(t("transfer.import.no_file"))).toBeInTheDocument();
  });

  it("a wrong passphrase is reported and forgotten", async () => {
    mockIPC((cmd, args) => {
      calls.push({ cmd, args: args as Record<string, unknown> });
      if (cmd === "list_profiles") return { profiles: [], active: null, os_keychain_available: true };
      if (cmd === "plugin:dialog|open") return "/home/me/Team.ncprofile";
      if (cmd === "read_import") throw { code: "profile.import.bad_passphrase_or_corrupt", params: {}, detail: null };
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    });
    const user = userEvent.setup();
    const { client } = renderWithProviders(<ImportDialog open onOpenChange={vitest.fn()} />);
    await user.click(screen.getByRole("button", { name: t("transfer.import.choose_file") }));
    const pass = await screen.findByLabelText(t("transfer.import.passphrase"));
    await user.type(pass, "wrong passphrase!");
    await user.click(screen.getByRole("button", { name: t("transfer.import.read") }));

    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.profile.import.bad_passphrase_or_corrupt"));
    expect(pass).toHaveValue("");
    await waitFor(() =>
      expect(JSON.stringify(client.getMutationCache().getAll().map((m) => m.state.variables))).not.toContain(
        "wrong passphrase!",
      ),
    );
  });
});
