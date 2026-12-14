import type {
  ConnectionConfig_Serialize,
  DataSourceKind,
  DriverInfoView,
  Environment,
  Paradigm,
  SecretUpdate,
  TlsMode,
} from "@/ipc/bindings";

/** A database type the form offers, with its default port. */
export interface KindChoice {
  kind: DataSourceKind;
  label: string;
  port: number;
}

/** The built-in list, used until `AppInfo.drivers` has loaded. */
export const KINDS: KindChoice[] = [
  { kind: "MySql", label: "MySQL", port: 3306 },
  { kind: "Postgres", label: "PostgreSQL", port: 5432 },
  { kind: "Redis", label: "Redis", port: 6379 },
  { kind: "Mongo", label: "MongoDB", port: 27017 },
];

/** The registered drivers (`AppInfo.drivers`) as form choices; the built-in list until they are known. */
export function kindChoices(drivers: DriverInfoView[] | undefined): KindChoice[] {
  if (!drivers?.length) return KINDS;
  return drivers.map((d) => ({ kind: d.kind, label: d.display_name, port: d.default_port }));
}

export const ENVIRONMENTS: Environment[] = ["Dev", "Staging", "Prod", "Other"];
export const TLS_MODES: TlsMode[] = ["Disable", "Prefer", "Require", "VerifyCa", "VerifyFull"];

export function defaultPort(kind: DataSourceKind, kinds: KindChoice[] = KINDS): number {
  return (kinds.find((k) => k.kind === kind) ?? KINDS.find((k) => k.kind === kind))?.port ?? 0;
}

/** Redis and MongoDB: every driver option has its own field (no free-form options text). */
export function hasOptionFields(kind: DataSourceKind): boolean {
  return kind === "Redis" || kind === "Mongo";
}

/** Before the drivers are known (`AppInfo.drivers`), the paradigm of the built-in drivers. */
const BUILT_IN_PARADIGM: Partial<Record<DataSourceKind, Paradigm>> = { Redis: "key_value", Mongo: "document" };

/** Which kind of workspace a connection of `kind` opens: its driver's `paradigm`. */
export function paradigmOf(kind: DataSourceKind, drivers: DriverInfoView[] | undefined): Paradigm {
  return drivers?.find((d) => d.kind === kind)?.paradigm ?? BUILT_IN_PARADIGM[kind] ?? "sql";
}

/** Only the SQL drivers connect through a Unix socket. */
export function supportsUnixSocket(kind: DataSourceKind): boolean {
  return kind === "MySql" || kind === "Postgres";
}

/** MongoDB refuses a TLS client certificate (`config.mongo_client_cert_unsupported`). */
export function supportsClientCert(kind: DataSourceKind): boolean {
  return kind !== "Mongo";
}

/**
 * A TLS mode the form offers for these settings. `reason` (an i18n key under
 * `connections.form.tls_reason`) is set when the driver would refuse the mode:
 * the option is shown disabled with that text.
 */
export interface TlsChoice {
  mode: TlsMode;
  reason: string | null;
}

export function tlsChoices(c: ConnectionConfig_Serialize): TlsChoice[] {
  const choices: TlsChoice[] = [];
  for (const mode of TLS_MODES) {
    let reason: string | null = null;
    if (c.kind === "Mongo" && mode === "VerifyCa") {
      // The MongoDB driver checks the chain and the host name together, or nothing:
      // hidden, unless a connection still has it (then shown, disabled).
      if (c.tls.mode !== "VerifyCa") continue;
      reason = "verify_ca_mongo";
    } else if (c.kind === "Mongo" && mode === "VerifyFull" && c.ssh) {
      reason = "verify_full_ssh";
    } else if (c.kind === "Redis" && mode === "VerifyCa" && c.options.mode === "cluster") {
      reason = "verify_ca_cluster";
    }
    choices.push({ mode, reason });
  }
  return choices;
}

/** A new connection with the spec defaults (TLS Prefer, 10 s connect, 30 s keepalive). */
export function newConfig(
  groupId: string | null,
  kind: DataSourceKind = "MySql",
  kinds: KindChoice[] = KINDS,
): ConnectionConfig_Serialize {
  return {
    id: crypto.randomUUID(),
    name: "",
    kind,
    group_id: groupId,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "", port: defaultPort(kind, kinds) } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  };
}

/**
 * A secret input of the form. The field always starts empty: a stored value is
 * never sent to the UI. `clear` asks to delete the stored value.
 */
export interface SecretField {
  value: string;
  clear: boolean;
}

export const EMPTY_SECRET: SecretField = { value: "", clear: false };

/** Typed value → Set; "clear" pressed → Clear; untouched → Keep. */
export function secretUpdate(f: SecretField): SecretUpdate {
  if (f.value !== "") return { Set: f.value };
  return f.clear ? "Clear" : "Keep";
}

export function tcpHost(c: ConnectionConfig_Serialize): string {
  return c.endpoint.Tcp?.host ?? "";
}

/** Amazon RDS host without the recommended TLS settings (VerifyFull + bundled RDS CA). */
export function suggestsRdsTls(c: ConnectionConfig_Serialize): boolean {
  const host = tcpHost(c).trim().toLowerCase().replace(/\.$/, "");
  return host.endsWith(".rds.amazonaws.com") && !(c.tls.mode === "VerifyFull" && c.tls.use_rds_bundle);
}

/** Prod connection whose TLS is off or may silently fall back to plaintext. */
export function prodWithoutTls(c: ConnectionConfig_Serialize): boolean {
  return c.environment === "Prod" && (c.tls.mode === "Disable" || c.tls.mode === "Prefer");
}

/** `key=value` lines ↔ the driver options map. Blank lines and lines without `=` are ignored. */
export function optionsToText(options: Partial<Record<string, string>>): string {
  return Object.entries(options)
    .map(([k, v]) => `${k}=${v ?? ""}`)
    .join("\n");
}

export function textToOptions(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of text.split("\n")) {
    const i = line.indexOf("=");
    const key = i > 0 ? line.slice(0, i).trim() : "";
    if (key) out[key] = line.slice(i + 1).trim();
  }
  return out;
}
