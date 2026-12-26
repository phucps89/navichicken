import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect } from "react";
import { useTabs } from "@/app/tabsStore";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { useTauriEvent } from "@/ipc/events";
import { cancelSave, flushTabs, restoreTabs, scheduleSave, useAutosaveError } from "./autosave";

export { AUTOSAVE_MAX_WAIT_MS, AUTOSAVE_MS, flushTabs, toEditorTabs, useAutosaveError } from "./autosave";

/** Emitted by the backend when the app is quitting; answered with `exit_ready` once the tabs are saved. */
export const EXIT_REQUESTED_EVENT = "app-exit-requested";

/** A field that commits on blur (a column name in the table designer) commits before the tabs are saved. */
function commitFocusedField() {
  (document.activeElement as HTMLElement | null)?.blur();
}

/**
 * Restores the open profile's editor tabs at start (and on every profile
 * switch), saves them [`AUTOSAVE_MS`] after the last change (at least
 * every [`AUTOSAVE_MAX_WAIT_MS`] while typing), and saves at once when the
 * window is closing or the app is quitting.
 */
export function useAutosaveTabs() {
  const profile = useActiveProfileId();

  // Quitting (menu Quit, ⌘Q): save, then let the app exit. The backend
  // exits on its own after a short timeout if this never answers.
  useTauriEvent<null>(EXIT_REQUESTED_EVENT, () => {
    commitFocusedField();
    void flushTabs()
      .catch(() => undefined)
      .then(() => call(commands.exitReady()))
      .catch(() => undefined);
  });

  useEffect(() => {
    cancelSave();
    useAutosaveError.setState({ error: null, phase: null });
    useTabs.getState().restore(null, []);
    if (profile === null) return;
    let current = true;
    call(commands.loadTabs()).then(
      (tabs) => {
        if (current) restoreTabs(profile, tabs);
      },
      (error: unknown) => {
        if (current) useAutosaveError.setState({ error, phase: "load" });
      },
    );
    return () => {
      current = false;
    };
  }, [profile]);

  useEffect(
    () =>
      useTabs.subscribe((s, prev) => {
        // A restore changes the profile: nothing to save back.
        if (s.profileId === null || s.profileId !== prev.profileId || s.tabs === prev.tabs) return;
        scheduleSave();
      }),
    [],
  );

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;
    try {
      getCurrentWindow()
        // The window closes once this resolves.
        .onCloseRequested(() => {
          commitFocusedField();
          return flushTabs().then(() => undefined);
        })
        .then((stop) => {
          if (mounted) unlisten = stop;
          else stop();
        })
        .catch(() => undefined);
    } catch {
      // No Tauri window (tests without one).
    }
    return () => {
      mounted = false;
      unlisten?.();
    };
  }, []);
}
