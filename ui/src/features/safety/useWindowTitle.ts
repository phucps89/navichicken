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
  const shown = useRef(name);
  useEffect(() => {
    if (shown.current === title) return;
    shown.current = title;
    getCurrentWindow()
      .setTitle(title)
      .catch((error: unknown) => console.warn("could not set the window title", error));
  }, [title]);
}
