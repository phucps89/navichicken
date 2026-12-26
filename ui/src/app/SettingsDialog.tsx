import { Keyboard } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { HistorySettings } from "@/features/history/HistorySettings";
import { KnownHostsSection } from "@/features/known-hosts/KnownHostsSection";
import { BackupSection } from "@/features/profile-transfer/BackupSection";
import type { Theme } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { shortcutLabel } from "@/lib/shortcuts";
import { useUiStore } from "@/stores/ui";
import { useAppSettings, useDdlSettings, useSaveAppSettings, useSaveDdlSettings } from "./queries";

const LANGUAGE_CHOICES = [
  { value: null, label: "language.system" },
  { value: "vi", label: "language.vi" },
  { value: "en", label: "language.en" },
] as const;

const THEME_CHOICES: { value: Theme; label: string }[] = [
  { value: "system", label: "theme.system" },
  { value: "light", label: "theme.light" },
  { value: "dark", label: "theme.dark" },
];

export function SettingsDialog() {
  const { t } = useTranslation();
  const open = useUiStore((s) => s.settingsOpen);
  const setOpen = useUiStore((s) => s.setSettingsOpen);
  const { data: settings, error: loadError } = useAppSettings();
  const save = useSaveAppSettings();
  const errorText = useErrorText();
  const language = settings?.language ?? null;
  const theme = settings?.theme ?? "system";
  const busy = !settings || save.isPending;

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("settings.title")}</DialogTitle>
          <DialogDescription>{t("settings.description")}</DialogDescription>
        </DialogHeader>
        <ChoiceGroup
          id="settings-language"
          label={t("settings.language")}
          choices={LANGUAGE_CHOICES.map((c) => ({ key: c.value ?? "system", label: t(c.label), selected: c.value === language }))}
          disabled={busy}
          onSelect={(key) => save.mutate({ language: key === "system" ? null : key, theme })}
        />
        <ChoiceGroup
          id="settings-theme"
          label={t("settings.theme")}
          choices={THEME_CHOICES.map((c) => ({ key: c.value, label: t(c.label), selected: c.value === theme }))}
          disabled={busy}
          onSelect={(key) => save.mutate({ language, theme: key as Theme })}
        />
        {/* app.json could not be read (e.g. it is corrupt): say why the choices are off. */}
        {loadError || save.error ? (
          <p role="alert" className="text-destructive">
            {errorText(loadError ?? save.error)}
          </p>
        ) : null}
        <div>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => {
              setOpen(false);
              useUiStore.getState().setShortcutsOpen(true);
            }}
          >
            <Keyboard />
            {t("shortcuts.hint", { label: t("shortcuts.open"), keys: shortcutLabel("global.shortcuts") })}
          </Button>
        </div>
        <DdlLockTimeout />
        <HistorySettings />
        <KnownHostsSection />
        <BackupSection />
      </DialogContent>
    </Dialog>
  );
}

/** How long a table change waits for a lock (1–600 s): saved on blur when valid, else the stored value comes back. */
function DdlLockTimeout() {
  const { t } = useTranslation();
  const id = useId();
  const errorText = useErrorText();
  const { data, error } = useDdlSettings();
  const save = useSaveDdlSettings();
  const stored = data?.lock_timeout_secs;
  // What is being typed; `null` shows the stored value.
  const [edit, setEdit] = useState<string | null>(null);
  const commit = () => {
    const secs = Number(edit);
    if (edit !== null && Number.isInteger(secs) && secs >= 1 && secs <= 600 && secs !== stored) {
      save.mutate({ lock_timeout_secs: secs });
    }
    setEdit(null);
  };
  return (
    <div className="grid gap-2">
      <Label htmlFor={id}>{t("settings.ddl_lock_timeout")}</Label>
      <Input
        id={id}
        type="number"
        min={1}
        max={600}
        className="w-28"
        value={edit ?? stored ?? ""}
        disabled={stored === undefined || save.isPending}
        onChange={(e) => setEdit(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
      />
      <p className="text-sm text-muted-foreground">{t("settings.ddl_lock_timeout_hint")}</p>
      {error || save.error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(error ?? save.error)}
        </p>
      ) : null}
    </div>
  );
}

function ChoiceGroup(props: {
  id: string;
  label: string;
  choices: { key: string; label: string; selected: boolean }[];
  disabled: boolean;
  onSelect: (key: string) => void;
}) {
  return (
    <div className="grid gap-2">
      <Label id={props.id}>{props.label}</Label>
      <div role="group" aria-labelledby={props.id} className="flex gap-2">
        {props.choices.map((c) => (
          <Button
            key={c.key}
            type="button"
            size="sm"
            variant={c.selected ? "default" : "outline"}
            aria-pressed={c.selected}
            disabled={props.disabled}
            onClick={() => c.selected || props.onSelect(c.key)}
          >
            {c.label}
          </Button>
        ))}
      </div>
    </div>
  );
}
