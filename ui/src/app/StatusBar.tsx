import { useTranslation } from "react-i18next";
import { useAppInfo } from "./queries";

export function StatusBar() {
  const { t, i18n } = useTranslation();
  const { data: info } = useAppInfo();
  return (
    <footer className="flex h-6 shrink-0 items-center gap-2 border-t px-2 text-xs text-muted-foreground">
      <span className="size-2 rounded-full bg-muted-foreground/40" aria-hidden />
      <span>{t("status.not_connected")}</span>
      <span className="ml-auto">{info ? t("status.version", { version: info.version }) : null}</span>
      <span aria-hidden>·</span>
      <span>{t(`language.${i18n.language === "vi" ? "vi" : "en"}`)}</span>
    </footer>
  );
}
