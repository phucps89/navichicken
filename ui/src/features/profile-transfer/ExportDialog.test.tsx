import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi as vitest } from "vitest";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ExportDialog } from "./ExportDialog";

const t = i18n.getFixedT("en");

function connection(id: string, name: string): ConnectionView_Serialize {
  return {
    config: {
      id,
      name,
      kind: "Postgres",
      group_id: null,
      environment: "Dev",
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
}

let calls: { cmd: string; args: Record<string, unknown> }[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_profiles":
        return {
          profiles: [{ id: "p1", name: "Team", protection: "os_keychain", created_at: "2026-12-12T00:00:00Z" }],
          active: "p1",
          os_keychain_available: true,
        };
      case "list_connections":
        return [connection("c1", "orders"), connection("c2", "billing")];
      case "plugin:dialog|save":
        return "/home/me/Team.ncprofile";
      case "export_profile":
        return 2;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("ExportDialog", () => {
  it("export_dialog_blocks_short_or_mismatched_passphrase", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ExportDialog open onOpenChange={vitest.fn()} />);
    const submit = await screen.findByRole("button", { name: t("transfer.export.submit") });
    const pass = screen.getByLabelText(t("transfer.export.passphrase"));
    const confirm = screen.getByLabelText(t("transfer.export.passphrase_confirm"));

    // Defaults from spec §11.4: every connection, passwords and saved queries, no history, no key files.
    await waitFor(() => expect(screen.getByRole("checkbox", { name: "orders" })).toBeChecked());
    expect(screen.getByRole("checkbox", { name: "billing" })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: t("transfer.export.include_secrets") })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: t("transfer.export.include_saved_queries") })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: t("transfer.export.include_history") })).not.toBeChecked();
    expect(screen.getByRole("checkbox", { name: t("transfer.export.embed_ssh_keys") })).not.toBeChecked();
    expect(screen.getByText(t("transfer.export.channel_reminder"))).toBeInTheDocument();

    // 11 characters (Vietnamese letters count as one each), even when both match.
    await user.type(pass, "mật khẩu ab");
    await user.type(confirm, "mật khẩu ab");
    expect(screen.getByText(t("transfer.export.too_short", { min: 12 }))).toBeInTheDocument();
    expect(submit).toBeDisabled();

    // Long enough but the two entries differ.
    await user.type(pass, "c");
    await user.type(confirm, "d");
    expect(screen.queryByText(t("transfer.export.too_short", { min: 12 }))).not.toBeInTheDocument();
    expect(screen.getByText(t("transfer.export.mismatch"))).toBeInTheDocument();
    expect(submit).toBeDisabled();
    await user.click(submit);
    expect(calls.some((c) => c.cmd === "plugin:dialog|save" || c.cmd === "export_profile")).toBe(false);

    // Matching: the save dialog opens on `.ncprofile` and the export runs.
    await user.clear(confirm);
    await user.type(confirm, "mật khẩu abc");
    expect(screen.queryByText(t("transfer.export.mismatch"))).not.toBeInTheDocument();
    await waitFor(() => expect(submit).toBeEnabled());
    await user.click(submit);

    await screen.findByText(t("transfer.export.done", { count: 2 }));
    const save = calls.find((c) => c.cmd === "plugin:dialog|save")!;
    expect(save.args).toMatchObject({
      options: { defaultPath: "Team.ncprofile", filters: [{ extensions: ["ncprofile"] }] },
    });
    expect(calls).toContainEqual({
      cmd: "export_profile",
      args: {
        opts: {
          connection_ids: null,
          include_secrets: true,
          include_saved_queries: true,
          include_history: false,
          embed_ssh_keys: false,
        },
        passphrase: "mật khẩu abc",
        path: "/home/me/Team.ncprofile",
      },
    });
    // The passphrase does not stay on screen.
    expect(pass).toHaveValue("");
    expect(confirm).toHaveValue("");
  });

  it("exports only the chosen connections and key files only with passwords", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ExportDialog open onOpenChange={vitest.fn()} />);
    const billing = await screen.findByRole("checkbox", { name: "billing" });
    await waitFor(() => expect(billing).toBeChecked());
    await user.click(billing);
    const secrets = screen.getByRole("checkbox", { name: t("transfer.export.include_secrets") });
    const keys = screen.getByRole("checkbox", { name: t("transfer.export.embed_ssh_keys") });
    await user.click(keys);
    expect(keys).toBeChecked();
    await user.click(secrets);
    expect(keys).toBeDisabled();
    expect(keys).not.toBeChecked();
    await user.click(secrets);

    // The strength meter (zxcvbn-ts) rates a common word as very weak, a long passphrase higher.
    const pass = screen.getByLabelText(t("transfer.export.passphrase"));
    await user.type(pass, "password");
    const meter = screen.getByRole("meter");
    const level = (l: string) => t("transfer.export.strength", { level: t(`transfer.export.strength_level.${l}`) });
    await waitFor(() => expect(meter).toHaveAttribute("aria-valuetext", level("very_weak")));
    await user.clear(pass);
    await user.type(pass, "correct horse battery");
    await waitFor(() => expect(Number(meter.getAttribute("aria-valuenow"))).toBeGreaterThanOrEqual(3));
    await user.type(screen.getByLabelText(t("transfer.export.passphrase_confirm")), "correct horse battery");
    await user.click(screen.getByRole("button", { name: t("transfer.export.submit") }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "export_profile")).toBe(true));
    expect(calls.find((c) => c.cmd === "export_profile")!.args.opts).toEqual({
      connection_ids: ["c1"],
      include_secrets: true,
      include_saved_queries: true,
      include_history: false,
      embed_ssh_keys: false,
    });
  });
});
