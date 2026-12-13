import { type DialogFilter, open, save } from "@tauri-apps/plugin-dialog";

declare global {
  interface Window {
    /**
     * E2E builds only: the path the next file dialog returns (`null` =
     * cancelled). WebDriver cannot drive the native dialogs, so the specs
     * (`ui/e2e`) set this instead.
     */
    __NC_E2E_DIALOG_PATH__?: string | null;
  }
}

/**
 * Whether this is an E2E build (`VITE_E2E=1`, set by `ui/wdio.conf.ts`).
 * Vite replaces the variable at build time, so release builds never read the
 * global above.
 */
function e2eBuild(): boolean {
  return import.meta.env.VITE_E2E === "1";
}

/** The path queued by an E2E spec, taken once; `undefined` when none is queued. */
function takeE2ePath(): string | null | undefined {
  if (!e2eBuild() || window.__NC_E2E_DIALOG_PATH__ === undefined) return undefined;
  const path = window.__NC_E2E_DIALOG_PATH__;
  delete window.__NC_E2E_DIALOG_PATH__;
  return path;
}

/** The native "save file" dialog: the chosen path, or `null` when cancelled. */
export async function saveFileDialog(options: { defaultPath?: string; filters?: DialogFilter[] }): Promise<string | null> {
  const queued = takeE2ePath();
  return queued !== undefined ? queued : save(options);
}

/** The native "open file" dialog for one file: its path, or `null` when cancelled. */
export async function openFileDialog(options: { filters?: DialogFilter[] }): Promise<string | null> {
  const queued = takeE2ePath();
  if (queued !== undefined) return queued;
  const picked = await open({ ...options, multiple: false, directory: false });
  return typeof picked === "string" ? picked : null;
}
