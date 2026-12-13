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
 * The path queued by an E2E spec, taken once; `undefined` when none is queued.
 * Only E2E builds (`VITE_E2E=1`, set by `ui/wdio.conf.ts`) read the global:
 * Vite replaces the variable at build time, and the check is written inline
 * (not in a helper) so the minifier drops the whole branch from release
 * builds; CI checks that `dist` never mentions the global.
 */
function takeE2ePath(): string | null | undefined {
  if (import.meta.env.VITE_E2E === "1") {
    if (window.__NC_E2E_DIALOG_PATH__ === undefined) return undefined;
    const path = window.__NC_E2E_DIALOG_PATH__;
    delete window.__NC_E2E_DIALOG_PATH__;
    return path;
  }
  return undefined;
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
