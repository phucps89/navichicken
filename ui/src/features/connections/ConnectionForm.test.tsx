import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi as vitest } from "vitest";
import { i18n } from "@/i18n";
import type { ConnectionConfig_Serialize, ConnectionView_Serialize, ParsedUri_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ConnectionForm } from "./ConnectionForm";

const t = i18n.getFixedT("en");

function config(over: Partial<ConnectionConfig_Serialize> = {}): ConnectionConfig_Serialize {
  return {
    id: "c1",
    name: "orders",
    kind: "MySql",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "db.internal", port: 3306 } },
    auth: { username: "app", method: "Password" },
    default_database: "shop",
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
    ...over,
  };
}

const noSecrets = {
  db_password: false,
  ssh_password: false,
  ssh_key_passphrase: false,
  ssh_private_key: false,
  tls_client_key: false,
};

let calls: { cmd: string; args: Record<string, unknown> }[];
let parsed: ParsedUri_Serialize;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  parsed = {
    config: config({
      id: "ignored",
      name: "shop@pasted.example",
      endpoint: { Tcp: { host: "pasted.example", port: 3307 } },
      auth: { username: "paste_user", method: "Password" },
      default_database: "pasted_db",
      tls: { mode: "Require", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    }),
    password: "pasted-pw",
  };
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_groups":
        return [];
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "parse_connection_uri":
        return parsed;
      case "test_connection":
        return {
          steps: [
            { step: "Tls", ok: true, elapsed_ms: 1, error: null, warnings: [] },
            { step: "DbAuth", ok: false, elapsed_ms: 9, error: { code: "db.auth_failed", params: {}, detail: null }, warnings: [] },
          ],
          server: null,
        };
      case "save_connection": {
        const input = (args as { input: { config: ConnectionConfig_Serialize } }).input;
        return { config: input.config, secrets: noSecrets };
      }
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

function edit(view: ConnectionView_Serialize, onDone = vitest.fn()) {
  renderWithProviders(<ConnectionForm initial={view} onDone={onDone} />);
  return onDone;
}

/** Code-like text is never rewritten by spell checking, autocorrection, autofill or capitalisation. */
function expectCodeInput(el: Element) {
  expect(el).toHaveAttribute("spellcheck", "false");
  expect(el).toHaveAttribute("autocomplete", "off");
  expect(el).toHaveAttribute("autocorrect", "off");
  expect(el).toHaveAttribute("autocapitalize", "off");
}

describe("ConnectionForm", () => {
  it("ConnectionForm_password_field_empty_and_shows_saved_hint", async () => {
    const user = userEvent.setup();
    const onDone = edit({ config: config(), secrets: { ...noSecrets, db_password: true } });
    const password = screen.getByLabelText(t("connections.form.password"));
    expect(password).toHaveValue("");
    expect(password).toHaveAttribute("type", "password");
    expect(password).toHaveAttribute("placeholder", t("connections.form.secret_saved"));
    const clear = screen.getByRole("button", { name: t("connections.form.clear_saved_password") });

    // Saving untouched keeps the stored password; "clear" sends Clear.
    await user.click(clear);
    expect(screen.getByText(t("connections.form.secret_will_clear"))).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    const save = calls.find((c) => c.cmd === "save_connection")!;
    const secrets = (save.args.input as { secrets: Record<string, unknown> }).secrets;
    expect(secrets.db_password).toBe("Clear");
    expect(secrets.ssh_password).toBe("Keep");
  });

  it("an untouched saved password is kept and a typed one is sent once", async () => {
    const user = userEvent.setup();
    const onDone = edit({ config: config(), secrets: { ...noSecrets, db_password: true } });
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    let secrets = (calls.find((c) => c.cmd === "save_connection")!.args.input as { secrets: Record<string, unknown> })
      .secrets;
    expect(secrets.db_password).toBe("Keep");

    calls = [];
    await user.type(screen.getByLabelText(t("connections.form.password")), "n3w");
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "save_connection")).toBe(true));
    secrets = (calls.find((c) => c.cmd === "save_connection")!.args.input as { secrets: Record<string, unknown> })
      .secrets;
    expect(secrets.db_password).toEqual({ Set: "n3w" });
  });

  it("ConnectionForm_paste_uri_fills_fields", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ConnectionForm initial={null} onDone={vitest.fn()} />);
    expect(screen.getByLabelText(t("connections.form.name"))).toHaveValue("");

    await user.click(screen.getByLabelText(t("connections.form.uri")));
    await user.paste("mysql://paste_user:pasted-pw@pasted.example:3307/pasted_db?ssl-mode=REQUIRED");

    await waitFor(() => expect(screen.getByLabelText(t("connections.form.host"))).toHaveValue("pasted.example"));
    expect(calls).toContainEqual({
      cmd: "parse_connection_uri",
      args: { kind: "MySql", uri: "mysql://paste_user:pasted-pw@pasted.example:3307/pasted_db?ssl-mode=REQUIRED" },
    });
    expect(screen.getByLabelText(t("connections.form.port"))).toHaveValue(3307);
    expect(screen.getByLabelText(t("connections.form.username"))).toHaveValue("paste_user");
    expect(screen.getByLabelText(t("connections.form.database"))).toHaveValue("pasted_db");
    expect(screen.getByLabelText(t("connections.form.password"))).toHaveValue("pasted-pw");
    expect(screen.getByLabelText(t("connections.form.name"))).toHaveValue("shop@pasted.example");
    // The URI (with its password) does not linger in the URI field.
    expect(screen.getByLabelText(t("connections.form.uri"))).toHaveValue("");
  });

  it("a failed paste leaves neither the URI nor its password in the form", async () => {
    const user = userEvent.setup();
    mockIPC((cmd) => {
      if (cmd === "list_groups") return [];
      if (cmd === "parse_connection_uri") throw { code: "config.invalid_uri", params: {}, detail: null };
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    });
    renderWithProviders(<ConnectionForm initial={null} onDone={vitest.fn()} />);
    const uri = screen.getByLabelText(t("connections.form.uri"));
    await user.click(uri);
    await user.paste("mysql://u:leaky-pw@h:bad/db");
    expect(await screen.findByText(t("errors.config.invalid_uri"))).toBeInTheDocument();
    expect(uri).toHaveValue("");

    // A URI typed and applied by hand is cleared the same way.
    await user.type(uri, "mysql://u:typed-pw@h:bad/db{Enter}");
    await waitFor(() => expect(uri).toHaveValue(""));
    const inputs = [...document.querySelectorAll("input, textarea")] as HTMLInputElement[];
    expect(inputs.map((i) => i.value).join(" ")).not.toMatch(/leaky-pw|typed-pw/);
    expect(document.body.textContent).not.toMatch(/leaky-pw|typed-pw/);
  });

  it("secrets typed into fields that are then hidden are not sent", async () => {
    const user = userEvent.setup();
    const onDone = edit({
      config: config({ ssh: { host: "bastion", port: 22, username: "ops", auth: "Password", keepalive_secs: 30 } }),
      secrets: noSecrets,
    });
    await user.type(screen.getByLabelText(t("connections.form.password")), "db-pw");
    await user.selectOptions(screen.getByLabelText(t("connections.form.auth_method")), "None");

    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_ssh") }));
    await user.type(screen.getByLabelText(t("connections.form.ssh_password")), "ssh-pw");
    await user.selectOptions(screen.getByLabelText(t("connections.form.ssh_auth")), "PrivateKeyStored");
    await user.type(screen.getByLabelText(t("connections.form.ssh_private_key")), "KEY");
    await user.type(screen.getByLabelText(t("connections.form.ssh_key_passphrase")), "kp");
    await user.click(screen.getByLabelText(t("connections.form.ssh_enabled")));

    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    const input = calls.find((c) => c.cmd === "save_connection")!.args.input as {
      config: ConnectionConfig_Serialize;
      secrets: Record<string, unknown>;
    };
    expect(input.config.ssh).toBeNull();
    expect(input.config.auth.method).toBe("None");
    expect(input.secrets).toEqual({
      db_password: "Keep",
      ssh_password: "Keep",
      ssh_key_passphrase: "Keep",
      ssh_private_key: "Keep",
      tls_client_key: "Keep",
    });
  });

  it("only the shown SSH secret of the chosen method is sent", async () => {
    const user = userEvent.setup();
    const onDone = edit({
      config: config({ ssh: { host: "bastion", port: 22, username: "ops", auth: "Password", keepalive_secs: 30 } }),
      secrets: noSecrets,
    });
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_ssh") }));
    await user.type(screen.getByLabelText(t("connections.form.ssh_password")), "ssh-pw");
    await user.selectOptions(screen.getByLabelText(t("connections.form.ssh_auth")), "Agent");
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    const secrets = (calls.find((c) => c.cmd === "save_connection")!.args.input as { secrets: Record<string, unknown> })
      .secrets;
    expect(secrets.ssh_password).toBe("Keep");
  });

  it("ConnectionForm_rds_host_suggests_verify_full", async () => {
    const user = userEvent.setup();
    edit({
      config: config({ endpoint: { Tcp: { host: "db.internal", port: 3306 } } }),
      secrets: noSecrets,
    });
    expect(screen.queryByText(t("connections.form.rds_hint"))).not.toBeInTheDocument();

    const host = screen.getByLabelText(t("connections.form.host"));
    await user.clear(host);
    await user.type(host, "shop.abc123.eu-west-1.rds.amazonaws.com");
    expect(screen.getByText(t("connections.form.rds_hint"))).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("connections.form.rds_apply") }));
    expect(screen.queryByText(t("connections.form.rds_hint"))).not.toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(screen.getByLabelText(t("connections.form.tls_mode"))).toHaveValue("VerifyFull");
    expect(screen.getByLabelText(t("connections.form.use_rds_bundle"))).toBeChecked();
  });

  it("warns when a Prod connection does not require TLS", async () => {
    edit({ config: config({ environment: "Prod" }), secrets: noSecrets });
    expect(screen.getByText(t("connections.form.prod_tls_warning"))).toBeInTheDocument();
  });

  it("shows the translated error when saving fails", async () => {
    const user = userEvent.setup();
    mockIPC((cmd) => {
      if (cmd === "list_groups") return [];
      if (cmd === "save_connection") throw { code: "config.missing_host", params: {}, detail: null };
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    });
    const onDone = edit({ config: config(), secrets: noSecrets });
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.config.missing_host"));
    expect(onDone).not.toHaveBeenCalled();
  });

  it("Test connection sends the form as it is and shows the report, saving nothing", async () => {
    const user = userEvent.setup();
    const onDone = edit({ config: config(), secrets: { ...noSecrets, db_password: true } });
    await user.type(screen.getByLabelText(t("connections.form.password")), "typed-pw");
    await user.click(screen.getByRole("button", { name: t("connections.test.button") }));
    const panel = await screen.findByRole("region", { name: t("connections.test.title") });
    await waitFor(() => expect(panel).toHaveTextContent(t("errors.db.auth_failed")));
    const test = calls.find((c) => c.cmd === "test_connection")!;
    const input = test.args.input as { config: ConnectionConfig_Serialize; secrets: Record<string, unknown> };
    expect(input.config.id).toBe("c1");
    expect(input.secrets.db_password).toEqual({ Set: "typed-pw" });
    expect(input.secrets.ssh_password).toBe("Keep");
    expect(calls.some((c) => c.cmd === "save_connection")).toBe(false);
    expect(onDone).not.toHaveBeenCalled();
  });

  it("host, user, database and URI fields take text as typed", () => {
    edit({ config: config(), secrets: noSecrets });
    for (const label of ["connections.form.uri", "connections.form.host", "connections.form.username", "connections.form.database"]) {
      expectCodeInput(screen.getAllByLabelText(t(label))[0]!);
    }
  });
});
