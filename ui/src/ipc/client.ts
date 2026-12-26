import type { TFunction } from "i18next";
import { useCallback } from "react";
import { useTranslation } from "react-i18next";
import type { IpcError_Serialize } from "./bindings";

/** The error every command returns: `{ code, params, detail }`. */
export type IpcError = IpcError_Serialize;

/** What a generated command resolves to (tauri-specta `ErrorHandlingMode::Result`). */
export type Result<T, E> = { status: "ok"; data: T } | { status: "error"; error: E };

export class IpcErrorException extends Error {
  readonly error: IpcError;

  constructor(error: IpcError) {
    super(error.code);
    this.name = "IpcErrorException";
    this.error = error;
  }
}

/** `{ code: string, ... }`, normalised to a full IpcError; anything else is `null`. */
function toIpcError(value: unknown): IpcError | null {
  if (!value || typeof value !== "object" || typeof (value as IpcError).code !== "string") return null;
  const e = value as Partial<IpcError> & { code: string };
  const params = e.params && typeof e.params === "object" ? e.params : {};
  return { code: e.code, params, detail: typeof e.detail === "string" ? e.detail : null };
}

/**
 * Unwraps a command result. A command's own error (`{ code, params, detail }`)
 * throws [`IpcErrorException`]. Anything else in the error branch is a Tauri-level
 * rejection (ACL denial, bad arguments, missing state), which Tauri sends as a
 * plain string: it throws a plain `Error` carrying that message.
 */
export async function call<T>(p: Promise<Result<T, IpcError>>): Promise<T> {
  const r = await p;
  if (r.status === "ok") return r.data;
  const ipc = toIpcError(r.error);
  if (ipc) throw new IpcErrorException(ipc);
  throw new Error(typeof r.error === "string" ? r.error : JSON.stringify(r.error));
}

function asIpcError(err: unknown): IpcError | null {
  return toIpcError(err instanceof IpcErrorException ? err.error : err);
}

/**
 * Codes with a sentence per `params.reason`, translated as
 * `errors.<code>_<reason>`. Any other reason gets the code's own sentence.
 */
const REASON_MESSAGES: Partial<Record<string, readonly string[]>> = {
  "config.invalid_uri": ["password_in_uri", "unencoded_char", "tls_conflict"],
  "db.server_error": ["metadata_changed", "columns_hidden"],
  "redis.command_refused": ["invalid_index"],
  "mongo.document_not_editable": ["duplicate_keys", "not_round_trippable"],
  "ddl.recreate_failed": ["restored", "drop_outcome_unknown", "create_outcome_unknown"],
  "ddl.probe_failed": ["outcome_unknown"],
};

/** The element a `ddl.unsupported_attribute` is about, by the param naming it (else a column). */
const ATTRIBUTE_OWNERS = ["index", "foreign_key", "check", "primary_key", "table"] as const;

const attributeOwner = (e: IpcError) => ATTRIBUTE_OWNERS.find((kind) => e.params[kind] !== undefined);

/**
 * The params an error's text is given. A `ddl.unsupported_attribute` also
 * gets `element`, the name of the element whatever its kind, so an attribute
 * sentence never shows a placeholder its sender left out.
 */
function messageParams(e: IpcError): Record<string, string> {
  if (e.code !== "ddl.unsupported_attribute") return e.params;
  const owner = attributeOwner(e);
  return { element: (owner && e.params[owner]) || e.params.column || "", ...e.params };
}

/**
 * The translation key of an error. A query timeout whose statement could not
 * be stopped (`outcome_unknown`) gets its own message: it may have completed.
 * A lost connection says the statement may have run unless the driver reports
 * it was never sent (`outcome = not_sent`).
 * Some codes pick their sentence by `params.reason` ([`REASON_MESSAGES`]).
 * `ddl.unsupported_attribute` says what to change for an attribute it knows,
 * else names the element's kind (keys tried in order).
 */
function messageKey(e: IpcError): string | string[] {
  if (e.code === "run.timeout" && e.params.outcome_unknown === "true") return "errors.run.timeout_outcome_unknown";
  // Any other outcome (none, "unknown", a value this UI does not know) may have run.
  if (e.code === "session.connection_lost" && e.params.outcome === "not_sent") {
    return "errors.session.connection_lost_not_sent";
  }
  if (e.code === "ddl.unsupported_attribute") {
    const owner = attributeOwner(e);
    const keys = [`errors.ddl.unsupported_attribute_${e.params.attribute}`];
    return [...keys, ...(owner ? [`errors.ddl.unsupported_attribute_${owner}`] : []), "errors.ddl.unsupported_attribute"];
  }
  const reason = e.params.reason;
  if (reason && REASON_MESSAGES[e.code]?.includes(reason)) return `errors.${e.code}_${reason}`;
  return `errors.${e.code}`;
}

/**
 * Display text for any error: `errors.<code>` translated with its params, then
 * the original `detail` (DB/SSH message) verbatim. Params go through `replace`
 * so a param can never be read as an i18next option (`lng`, `count`, ...).
 */
export function errorText(t: TFunction, err: unknown): string {
  const ipc = asIpcError(err);
  let message: string;
  let detail: string | null;
  if (ipc) {
    message = t(messageKey(ipc), {
      replace: messageParams(ipc),
      defaultValue: t("errors.unknown", { replace: { code: ipc.code } }),
    });
    detail = ipc.detail;
  } else {
    message = t("errors.unexpected");
    detail = err instanceof Error ? err.message : String(err);
  }
  return detail ? `${message} ${t("errors.details_label")} ${detail}` : message;
}

/** `(err) => string` in the current language. */
export function useErrorText(): (err: unknown) => string {
  const { t } = useTranslation();
  return useCallback((err: unknown) => errorText(t, err), [t]);
}
