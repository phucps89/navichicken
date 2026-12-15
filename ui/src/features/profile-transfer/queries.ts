import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { TFunction } from "i18next";
import { useSessions } from "@/features/connections/sessionStore";
import { flushTabs } from "@/features/sql-editor/autosave";
import { commands, type ConflictResolution, type ExportOptions_Deserialize, type ImportTargetInput } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** `.ncprofile`: the default of the save and open dialogs. */
export const PROFILE_FILE_EXTENSION = "ncprofile";

/** Minimum export passphrase length, in characters (as the backend counts them). */
export const MIN_EXPORT_PASSPHRASE_CHARS = 12;

/** Characters (code points), not UTF-16 units: "ậ" counts once, like Rust's `chars()`. */
export function charCount(s: string): number {
  return [...s].length;
}

/** A profile name as a default file name: characters no OS allows in a file name become `_`. */
export function safeFileName(name: string): string {
  return name.replace(/[/\\:*?"<>|]/g, "_");
}

/** The native file dialog itself failed (not cancelled): a message plus the plugin's text. */
export function dialogErrorText(t: TFunction, error: unknown): string {
  const detail = error instanceof Error ? error.message : String(error);
  return `${t("transfer.dialog_failed")} ${t("errors.details_label")} ${detail}`;
}

/** Drops the backend's pending bundle of an import that will not be applied. Failures are harmless (it expires). */
export function discardImport(token: string): void {
  void call(commands.discardImport(token)).catch(() => undefined);
}

/**
 * These mutations carry passphrases in their variables: they are dropped from
 * the mutation cache as soon as nothing observes them (and the dialogs reset
 * them after use).
 */
const SECRET_MUTATION = { gcTime: 0 } as const;

export function useExportProfile() {
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: ({ opts, passphrase, path }: { opts: ExportOptions_Deserialize; passphrase: string; path: string }) =>
      call(commands.exportProfile(opts, passphrase, path)),
  });
}

/** Decrypts a file; the bundle stays in the backend, only the preview and a token come back. */
export function useReadImport() {
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: ({ path, passphrase }: { path: string; passphrase: string }) =>
      call(commands.readImport(path, passphrase)),
  });
}

export function useApplyImport() {
  const client = useQueryClient();
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: async ({
      token,
      target,
      resolutions,
    }: {
      token: string;
      target: ImportTargetInput;
      resolutions: Record<string, ConflictResolution>;
    }) => {
      // A new profile is opened by the import: pending tab edits belong to the one being left.
      if (target.kind === "new_profile") await flushTabs();
      return call(commands.applyImport(token, target, resolutions));
    },
    // Open connections whose environment or read-only flag the import changed were closed by the backend.
    onSuccess: ({ closed }) => {
      for (const id of closed) useSessions.getState().closedForSettings(id);
    },
    // Connections changed, or a new profile is open (also when the import failed halfway).
    onSettled: () => client.invalidateQueries(),
  });
}
