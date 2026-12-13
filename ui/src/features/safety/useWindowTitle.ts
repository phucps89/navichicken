import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import type { Environment } from "@/ipc/bindings";

/**
 * Keeps the window title in step with the active tab's environment:
 * "[PROD] Navichicken" while it is a Prod connection, else the app name.
 * The window starts with the app name (tauri.conf.json), so nothing is set
 * until the title must change.
 */
export function useWindowTitle(environment: Environment | null) {
  const { t } = useTranslation();
  const name = t("app.name");
  const title = environment === "Prod" ? t("app.title_prod", { name }) : name;
  /** The title the window has (set successfully). */
  const shown = useRef(name);
  /** The title it should have (the latest asked for). */
  const wanted = useRef(name);
  useEffect(() => {
    wanted.current = title;
    const apply = (next: string) => {
      getCurrentWindow()
        .setTitle(next)
        .then(
          () => {
            shown.current = next;
            // Another title was asked for while this one was being set.
            if (wanted.current !== next) apply(wanted.current);
          },
          // Not recorded as shown: the next change sets it again.
          (error: unknown) => console.warn("could not set the window title", error),
        );
    };
    if (shown.current !== title) apply(title);
  }, [title]);
}
