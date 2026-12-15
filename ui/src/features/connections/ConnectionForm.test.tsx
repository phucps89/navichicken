import { mockIPC } from "@tauri-apps/api/mocks";
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi as vitest } from "vitest";
import { i18n } from "@/i18n";
import type {
  AppInfo,
  ConnectionConfig_Serialize,
  ConnectionView_Serialize,
  DataSourceKind,
  ParsedUri_Serialize,
} from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ConnectionClosedBar } from "./ConnectionClosed";
import { ConnectionForm } from "./ConnectionForm";
import { KINDS, kindChoices, newConfig } from "./formModel";
import { useSessions } from "./sessionStore";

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

const appInfo: AppInfo = {
  version: "0.2.0",
  os: "macos",
  drivers: [
    { kind: "MySql", display_name: "MySQL", default_port: 3306, paradigm: "sql", capabilities: [] },
    { kind: "Postgres", display_name: "PostgreSQL", default_port: 5432, paradigm: "sql", capabilities: [] },
    { kind: "Redis", display_name: "Redis", default_port: 6379, paradigm: "key_value", capabilities: [] },
    { kind: "Mongo", display_name: "MongoDB", default_port: 27017, paradigm: "document", capabilities: [] },
  ],
};

function redisConfig(over: Partial<ConnectionConfig_Serialize> = {}): ConnectionConfig_Serialize {
  return config({
    name: "cache",
    kind: "Redis",
    endpoint: { Tcp: { host: "cache.internal", port: 6379 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    ...over,
  });
}

function mongoConfig(over: Partial<ConnectionConfig_Serialize> = {}): ConnectionConfig_Serialize {
  return config({
    name: "docs",
    kind: "Mongo",
    endpoint: { Tcp: { host: "docs.internal", port: 27017 } },
    default_database: "app",
    ...over,
  });
}

let calls: { cmd: string; args: Record<string, unknown> }[];
let parsed: ParsedUri_Serialize;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useSessions.getState().reset();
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
      case "get_app_info":
        return appInfo;
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "parse_connection_uri":
        return parsed;
      case "list_connections":
        return [{ config: redisConfig(), secrets: noSecrets }];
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

/** The `input` of the last `save_connection` call. */
function savedInput() {
  const save = calls.filter((c) => c.cmd === "save_connection").at(-1)!;
  return save.args.input as { config: ConnectionConfig_Serialize; secrets: Record<string, unknown> };
}

function tlsOption(mode: string): HTMLOptionElement | undefined {
  const select = screen.getByLabelText(t("connections.form.tls_mode")) as HTMLSelectElement;
  return [...select.options].find((o) => o.value === mode);
}

describe("ConnectionForm for Redis and MongoDB", () => {
  it("formModel_defaults_per_kind", async () => {
    const ports: [DataSourceKind, number][] = [
      ["MySql", 3306],
      ["Postgres", 5432],
      ["Redis", 6379],
      ["Mongo", 27017],
    ];
    const fromDrivers = kindChoices(appInfo.drivers);
    expect(fromDrivers.map((k) => [k.kind, k.label, k.port])).toEqual([
      ["MySql", "MySQL", 3306],
      ["Postgres", "PostgreSQL", 5432],
      ["Redis", "Redis", 6379],
      ["Mongo", "MongoDB", 27017],
    ]);
    // Without AppInfo the built-in list says the same.
    expect(kindChoices(undefined)).toEqual(KINDS);
    for (const [kind, port] of ports) {
      for (const c of [newConfig(null, kind), newConfig("g1", kind, fromDrivers)]) {
        expect(c.kind).toBe(kind);
        expect(c.endpoint).toEqual({ Tcp: { host: "", port } });
        expect(c.tls.mode).toBe("Prefer");
        expect(c.options).toEqual({});
      }
    }
    expect(newConfig(null).kind).toBe("MySql");

    // The form lists the drivers of AppInfo and moves the default port with the kind.
    const user = userEvent.setup();
    renderWithProviders(<ConnectionForm initial={null} onDone={vitest.fn()} />);
    const kind = screen.getByLabelText(t("connections.form.kind"));
    await waitFor(() => expect(screen.getByRole("option", { name: "MongoDB" })).toBeInTheDocument());
    await user.selectOptions(kind, "Redis");
    expect(screen.getByLabelText(t("connections.form.port"))).toHaveValue(6379);
    await user.selectOptions(kind, "Mongo");
    expect(screen.getByLabelText(t("connections.form.port"))).toHaveValue(27017);
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(screen.getByLabelText(t("connections.form.tls_mode"))).toHaveValue("Prefer");
  });

  it("ConnectionForm_redis_shows_db_mode_separator_and_cluster_ssh_warning", async () => {
    const user = userEvent.setup();
    const onDone = edit({ config: redisConfig(), secrets: noSecrets });
    const db = screen.getByLabelText(t("connections.form.redis.db"));
    const mode = screen.getByLabelText(t("connections.form.redis.mode"));
    const separator = screen.getByLabelText(t("connections.form.redis.key_separator"));
    expect(db).toHaveAttribute("type", "number");
    expect(mode).toHaveValue("standalone");
    expect(separator).toHaveValue(":");
    expectCodeInput(separator);
    // Redis has a database index, not a database name, and no driver options text.
    expect(screen.queryByLabelText(t("connections.form.database"))).not.toBeInTheDocument();

    await user.type(db, "3");
    await user.clear(separator);
    await user.type(separator, "/");
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(savedInput().config.options).toEqual({ db: "3", key_separator: "/" });

    // Cluster: one database (the field is disabled) and no SSH tunnel.
    await user.selectOptions(mode, "cluster");
    expect(db).toBeDisabled();
    expect(screen.getByText(t("connections.form.redis.db_cluster_hint"))).toBeInTheDocument();
    expect(screen.queryByText(t("connections.form.redis.cluster_ssh_warning"))).not.toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_ssh") }));
    await user.click(screen.getByLabelText(t("connections.form.ssh_enabled")));
    expect(screen.getByText(t("connections.form.redis.cluster_ssh_warning"))).toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_general") }));
    const error = screen.getByText(t("connections.form.redis.cluster_ssh_error"));
    expect(error).toHaveClass("text-destructive");
    expect(screen.getByLabelText(t("connections.form.redis.mode"))).toHaveAttribute("aria-invalid", "true");

    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(savedInput().config.options).toEqual({ mode: "cluster", key_separator: "/" }));
  });

  it("ConnectionForm_redis_cluster_disables_verify_ca", async () => {
    const user = userEvent.setup();
    edit({ config: redisConfig({ options: { mode: "cluster" } }), secrets: noSecrets });
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(tlsOption("VerifyCa")).toBeDisabled();
    expect(tlsOption("VerifyCa")).toHaveAttribute("title", t("connections.form.tls_reason.verify_ca_cluster"));
    expect(screen.getByText(t("connections.form.tls_reason.verify_ca_cluster"))).toBeInTheDocument();
    expect(tlsOption("VerifyFull")).toBeEnabled();
    // Redis takes a client certificate.
    expect(screen.getByLabelText(t("connections.form.client_cert"))).toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_general") }));
    await user.selectOptions(screen.getByLabelText(t("connections.form.redis.mode")), "standalone");
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(tlsOption("VerifyCa")).toBeEnabled();
    expect(screen.queryByText(t("connections.form.tls_reason.verify_ca_cluster"))).not.toBeInTheDocument();
  });

  it("ConnectionForm_mongo_ssh_sets_direct_connection_and_warns", async () => {
    const user = userEvent.setup();
    const onDone = edit({ config: mongoConfig({ options: { authSource: "admin" } }), secrets: noSecrets });
    const direct = screen.getByLabelText(t("connections.form.mongo.direct_connection"));
    expect(direct).not.toBeChecked();
    expect(direct).toBeEnabled();
    expect(screen.getByLabelText(t("connections.form.mongo.auth_source"))).toHaveValue("admin");
    expect(screen.queryByText(t("connections.form.mongo.ssh_warning"))).not.toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_ssh") }));
    await user.click(screen.getByLabelText(t("connections.form.ssh_enabled")));
    expect(screen.getByText(t("connections.form.mongo.ssh_warning"))).toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_general") }));
    const directNow = screen.getByLabelText(t("connections.form.mongo.direct_connection"));
    expect(directNow).toBeChecked();
    expect(directNow).toBeDisabled();
    expect(screen.getByText(t("connections.form.mongo.direct_ssh_hint"))).toBeInTheDocument();

    // Through the tunnel the certificate cannot name 127.0.0.1.
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(tlsOption("VerifyFull")).toBeDisabled();
    expect(screen.getByText(t("connections.form.tls_reason.verify_full_ssh"))).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(savedInput().config.options).toEqual({ authSource: "admin", directConnection: "true" });
    expect(savedInput().config.ssh).not.toBeNull();
  });

  it("ConnectionForm_mongo_hides_verify_ca_and_client_cert", async () => {
    const user = userEvent.setup();
    const onDone = edit({ config: mongoConfig(), secrets: noSecrets });
    // Mongo connects by host or by URI, never by Unix socket.
    const endpoint = screen.getByLabelText(t("connections.form.endpoint")) as HTMLSelectElement;
    expect([...endpoint.options].map((o) => o.value)).toEqual(["tcp", "uri"]);
    expect(screen.queryByLabelText(t("connections.form.options"))).not.toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(tlsOption("VerifyCa")).toBeUndefined();
    expect(tlsOption("VerifyFull")).toBeEnabled();
    expect(screen.queryByLabelText(t("connections.form.client_cert"))).not.toBeInTheDocument();
    expect(screen.queryByLabelText(t("connections.form.client_key"))).not.toBeInTheDocument();
    expect(screen.getByLabelText(t("connections.form.ca_cert"))).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(savedInput().secrets.tls_client_key).toBe("Keep");
    expect(savedInput().config.tls.client_cert_path).toBeNull();
  });

  it("ConnectionForm_paste_rediss_uri_fills_tls_db_and_password", async () => {
    const user = userEvent.setup();
    parsed = {
      config: redisConfig({
        id: "ignored",
        name: "cache.example",
        endpoint: { Tcp: { host: "cache.example", port: 6380 } },
        auth: { username: "default", method: "Password" },
        tls: { mode: "VerifyFull", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
        options: { db: "2" },
      }),
      password: "s3cret-pw",
    };
    const onDone = vitest.fn();
    renderWithProviders(<ConnectionForm initial={null} onDone={onDone} />);
    await user.click(screen.getByLabelText(t("connections.form.uri")));
    await user.paste("rediss://default:s3cret-pw@cache.example:6380/2");

    await waitFor(() => expect(screen.getByLabelText(t("connections.form.kind"))).toHaveValue("Redis"));
    expect(calls).toContainEqual({
      cmd: "parse_connection_uri",
      args: { kind: "Redis", uri: "rediss://default:s3cret-pw@cache.example:6380/2" },
    });
    expect(screen.getByLabelText(t("connections.form.host"))).toHaveValue("cache.example");
    expect(screen.getByLabelText(t("connections.form.port"))).toHaveValue(6380);
    expect(screen.getByLabelText(t("connections.form.redis.db"))).toHaveValue(2);
    expect(screen.getByLabelText(t("connections.form.password"))).toHaveValue("s3cret-pw");
    expect(screen.getByLabelText(t("connections.form.uri"))).toHaveValue("");
    await user.click(screen.getByRole("tab", { name: t("connections.form.tab_tls") }));
    expect(screen.getByLabelText(t("connections.form.tls_mode"))).toHaveValue("VerifyFull");

    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    const input = savedInput();
    expect(input.config.options).toEqual({ db: "2" });
    expect(input.secrets.db_password).toEqual({ Set: "s3cret-pw" });
    // The password reaches the secret only, never the stored settings.
    expect(JSON.stringify(input.config)).not.toContain("s3cret-pw");
  });

  it("ConnectionForm_paste_srv_uri_switches_to_uri_mode", async () => {
    const user = userEvent.setup();
    parsed = {
      config: mongoConfig({
        id: "ignored",
        name: "app@cluster0.example.net",
        endpoint: { Uri: { uri: "mongodb+srv://u@cluster0.example.net/app" } },
        auth: { username: "u", method: "Password" },
        tls: { mode: "VerifyFull", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
        options: { authSource: "admin" },
      }),
      password: "srv-pw",
    };
    const onDone = vitest.fn();
    renderWithProviders(<ConnectionForm initial={null} onDone={onDone} />);
    await user.click(screen.getByLabelText(t("connections.form.uri")));
    await user.paste("mongodb+srv://u:srv-pw@cluster0.example.net/app?authSource=admin");

    await waitFor(() => expect(screen.getByLabelText(t("connections.form.kind"))).toHaveValue("Mongo"));
    expect(calls).toContainEqual({
      cmd: "parse_connection_uri",
      args: { kind: "Mongo", uri: "mongodb+srv://u:srv-pw@cluster0.example.net/app?authSource=admin" },
    });
    expect(screen.getByLabelText(t("connections.form.endpoint"))).toHaveValue("uri");
    expect(screen.queryByLabelText(t("connections.form.host"))).not.toBeInTheDocument();
    const endpointUri = screen.getByDisplayValue("mongodb+srv://u@cluster0.example.net/app");
    expectCodeInput(endpointUri);
    // The hint points to a host list for when the SRV name cannot be resolved.
    expect(screen.getByText(t("connections.form.mongo.uri_hint"))).toBeInTheDocument();
    expect(screen.getByLabelText(t("connections.form.mongo.auth_source"))).toHaveValue("admin");
    expect(screen.getByLabelText(t("connections.form.password"))).toHaveValue("srv-pw");

    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    const input = savedInput();
    expect(input.config.endpoint).toEqual({ Uri: { uri: "mongodb+srv://u@cluster0.example.net/app" } });
    expect(input.config.options).toEqual({ authSource: "admin" });
    expect(input.secrets.db_password).toEqual({ Set: "srv-pw" });
    expect(JSON.stringify(input.config)).not.toContain("srv-pw");
  });

  it("renaming an open connection says the new name applies after reconnecting", async () => {
    const user = userEvent.setup();
    edit({ config: redisConfig(), secrets: noSecrets });
    const name = screen.getByLabelText(t("connections.form.name"));
    await user.type(name, "-2");
    // Not open: nothing to say.
    expect(screen.queryByText(t("connections.form.rename_open_notice"))).not.toBeInTheDocument();

    act(() =>
      useSessions.getState().opened({ conn_id: "c1", server: { product: "Redis", version: "7.2" }, via_tunnel: false, warnings: [] }),
    );
    expect(await screen.findByText(t("connections.form.rename_open_notice"))).toBeInTheDocument();
    // Back to the name it was opened with: the notice goes away.
    await user.clear(name);
    await user.type(name, "cache");
    expect(screen.queryByText(t("connections.form.rename_open_notice"))).not.toBeInTheDocument();
  });

  it.each([
    ["environment", async (user: ReturnType<typeof userEvent.setup>) => user.selectOptions(screen.getByLabelText(t("connections.form.environment")), "Prod")],
    ["read-only", async (user: ReturnType<typeof userEvent.setup>) => user.click(screen.getByLabelText(t("connections.form.read_only")))],
  ] as const)("saving a changed %s of an open connection closes it and says why", async (_what, change) => {
    const user = userEvent.setup();
    act(() =>
      useSessions.getState().opened({ conn_id: "c1", server: { product: "Redis", version: "7.2" }, via_tunnel: false, warnings: [] }),
    );
    const onDone = vitest.fn();
    renderWithProviders(
      <>
        <ConnectionForm initial={{ config: redisConfig(), secrets: noSecrets }} onDone={onDone} />
        <ConnectionClosedBar connId="c1" />
      </>,
    );
    expect(screen.queryByText(t("connections.form.safety_open_notice"))).not.toBeInTheDocument();
    await change(user);
    // Before saving: saving will close it.
    expect(await screen.findByText(t("connections.form.safety_open_notice"))).toBeInTheDocument();
    expect(screen.queryByText(t("connections.form.rename_open_notice"))).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    // After: shown as closed, with the reason and a way to open it again.
    expect(useSessions.getState().open.c1).toBeUndefined();
    const bar = await screen.findByRole("status");
    expect(bar).toHaveTextContent(t("tabs.disconnected.settings_changed", { name: "cache" }));
    expect(bar).toContainElement(screen.getByRole("button", { name: t("editor.open_connection") }));
    // Opened again: the reason is gone with the closed state.
    act(() =>
      useSessions.getState().opened({ conn_id: "c1", server: { product: "Redis", version: "7.2" }, via_tunnel: false, warnings: [] }),
    );
    act(() => useSessions.getState().closed("c1"));
    expect(await screen.findByRole("status")).toHaveTextContent(t("tabs.disconnected.closed", { name: "cache" }));
  });

  it("a name-only change of an open connection keeps it open", async () => {
    const user = userEvent.setup();
    act(() =>
      useSessions.getState().opened({ conn_id: "c1", server: { product: "Redis", version: "7.2" }, via_tunnel: false, warnings: [] }),
    );
    const onDone = edit({ config: redisConfig(), secrets: noSecrets });
    await user.type(screen.getByLabelText(t("connections.form.name")), "-2");
    expect(screen.getByText(t("connections.form.rename_open_notice"))).toBeInTheDocument();
    expect(screen.queryByText(t("connections.form.safety_open_notice"))).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("connections.form.save") }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(useSessions.getState().open.c1).toBeDefined();
  });
});
