import { useId } from "react";
import { useTranslation } from "react-i18next";
import { Label } from "@/components/ui/label";
import { useActiveProfileId } from "@/features/profile/queries";
import { useErrorText } from "@/ipc/client";
import { useHistoryEnabled, useSetHistoryEnabled } from "./queries";

/**
 * Settings → Query history: whether this profile records the statements it
 * runs. Takes effect at once; entries already stored are kept.
 */
export function HistorySettings() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const profile = useActiveProfileId();
  const enabled = useHistoryEnabled();
  const set = useSetHistoryEnabled();
  const error = enabled.error ?? set.error;
  return (
    <section className="grid gap-2" aria-labelledby={`${id}-title`}>
      <Label id={`${id}-title`}>{t("history.settings.title")}</Label>
      <label className="flex items-center gap-2 text-sm">
        <input
          type="checkbox"
          checked={enabled.data ?? true}
          disabled={profile === null || enabled.data === undefined || set.isPending}
          onChange={(e) => set.mutate(e.target.checked)}
        />
        {t("history.settings.enabled")}
      </label>
      <p className="text-sm text-muted-foreground">
        {profile === null ? t("history.settings.no_profile") : t("history.settings.description")}
      </p>
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(error)}
        </p>
      ) : null}
    </section>
  );
}
