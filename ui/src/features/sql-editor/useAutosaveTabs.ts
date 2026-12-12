import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect } from "react";
import { useTabs } from "@/app/tabsStore";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { cancelSave, flushTabs, fromEditorTab, scheduleSave, useAutosaveError } from "./autosave";

export { AUTOSAVE_MS, flushTabs, toEditorTabs, useAutosaveError } from "./autosave";

/**
 * Restores the open profile's editor tabs at start (and on every profile
 * switch), saves them [`AUTOSAVE_MS`] after the last change, and saves at
 * once when the window is closing.
 */
export function useAutosaveTabs() {
  const profile = useActiveProfileId();

  useEffect(() => {
    cancelSave();
    useTabs.getState().restore(null, []);
    if (profile === null) return;
    let current = true;
    call(commands.loadTabs()).then(
      (tabs) => {
        if (current) useTabs.getState().restore(profile, tabs.map(fromEditorTab));
      },
      (error: unknown) => {
        if (current) useAutosaveError.setState({ error });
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
        .onCloseRequested(() => flushTabs())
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
