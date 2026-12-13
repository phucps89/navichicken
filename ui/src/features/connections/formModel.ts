import type {
  ConnectionConfig_Serialize,
  DataSourceKind,
  Environment,
  SecretUpdate,
  TlsMode,
} from "@/ipc/bindings";

export const KINDS: { kind: DataSourceKind; label: string; port: number }[] = [
  { kind: "MySql", label: "MySQL", port: 3306 },
  { kind: "Postgres", label: "PostgreSQL", port: 5432 },
];

export const ENVIRONMENTS: Environment[] = ["Dev", "Staging", "Prod", "Other"];
export const TLS_MODES: TlsMode[] = ["Disable", "Prefer", "Require", "VerifyCa", "VerifyFull"];

export function defaultPort(kind: DataSourceKind): number {
  return KINDS.find((k) => k.kind === kind)?.port ?? 0;
}

/** A new connection with the spec defaults (TLS Prefer, 10 s connect, 30 s keepalive). */
export function newConfig(groupId: string | null): ConnectionConfig_Serialize {
  return {
    id: crypto.randomUUID(),
    name: "",
    kind: "MySql",
    group_id: groupId,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "", port: defaultPort("MySql") } },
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
