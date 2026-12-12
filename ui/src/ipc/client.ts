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

/** Unwraps a command result, throwing [`IpcErrorException`] on the error branch. */
export async function call<T>(p: Promise<Result<T, IpcError>>): Promise<T> {
  const r = await p;
  if (r.status === "ok") return r.data;
  throw new IpcErrorException(r.error);
}

function asIpcError(err: unknown): IpcError | null {
  if (err instanceof IpcErrorException) return err.error;
  if (err && typeof err === "object" && typeof (err as IpcError).code === "string") {
    const e = err as Partial<IpcError> & { code: string };
    return { code: e.code, params: e.params ?? {}, detail: e.detail ?? null };
  }
  return null;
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
    message = t(`errors.${ipc.code}`, {
      replace: ipc.params,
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
