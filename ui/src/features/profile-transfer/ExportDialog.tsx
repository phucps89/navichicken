import { type FormEvent, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useConnections } from "@/features/connections/queries";
import { useProfiles } from "@/features/profile/queries";
import type { ExportOptions_Deserialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { saveFileDialog } from "@/lib/fileDialog";
import { usePassphraseStrength } from "./passphraseStrength";
import {
  MIN_EXPORT_PASSPHRASE_CHARS,
  PROFILE_FILE_EXTENSION,
  charCount,
  dialogErrorText,
  safeFileName,
  useExportProfile,
} from "./queries";

/** Export the open profile to an encrypted `.ncprofile` file (spec §11.4). */
export function ExportDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const { t } = useTranslation();
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{t("transfer.export.title")}</DialogTitle>
          <DialogDescription>{t("transfer.export.description")}</DialogDescription>
        </DialogHeader>
        {open ? <ExportForm /> : null}
      </DialogContent>
    </Dialog>
  );
}

type Options = Omit<ExportOptions_Deserialize, "connection_ids">;

type Outcome = { kind: "done"; count: number } | { kind: "error"; error: unknown } | { kind: "dialog_error"; error: unknown };

/** Defaults from spec §11.4. */
const DEFAULT_OPTIONS: Options = {
  include_secrets: true,
  include_saved_queries: true,
  include_history: false,
  embed_ssh_keys: false,
};

const OPTION_KEYS = ["include_secrets", "include_saved_queries", "include_history", "embed_ssh_keys"] as const;

function ExportForm() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const { data: profiles } = useProfiles();
  const connections = useConnections().data ?? [];
  const exportProfile = useExportProfile();
  const profileName = profiles?.profiles.find((p) => p.id === profiles.active)?.name ?? "profile";

  // Ids left out; everything else is exported (so new connections default to included).
  const [excluded, setExcluded] = useState<ReadonlySet<string>>(new Set());
  const [options, setOptions] = useState<Options>(DEFAULT_OPTIONS);
  const [passphrase, setPassphrase] = useState("");
  const [confirm, setConfirm] = useState("");
  const strength = usePassphraseStrength(passphrase);
  // Kept here rather than in the mutation, which is reset so it forgets the passphrase.
  const [outcome, setOutcome] = useState<Outcome | null>(null);

  const selected = connections.filter((c) => !excluded.has(c.config.id));
  const tooShort = passphrase !== "" && charCount(passphrase) < MIN_EXPORT_PASSPHRASE_CHARS;
  const mismatch = !tooShort && confirm !== "" && passphrase !== confirm;
  const valid = charCount(passphrase) >= MIN_EXPORT_PASSPHRASE_CHARS && passphrase === confirm;
  const noneSelected = selected.length === 0;
  const canSubmit = valid && !noneSelected && profiles?.active != null && !exportProfile.isPending;

  const toggle = (connectionId: string, include: boolean) =>
    setExcluded((prev) => {
      const next = new Set(prev);
      if (include) next.delete(connectionId);
      else next.add(connectionId);
      return next;
    });

  const setOption = (key: keyof Options, value: boolean) =>
    setOptions((prev) => ({
      ...prev,
      [key]: value,
      // A private key is a secret: embedding only goes with saved secrets.
      ...(key === "include_secrets" && !value ? { embed_ssh_keys: false } : {}),
    }));

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!canSubmit) return;
    setOutcome(null);
    let path: string | null;
    try {
      path = await saveFileDialog({
        defaultPath: `${safeFileName(profileName)}.${PROFILE_FILE_EXTENSION}`,
        filters: [{ name: t("transfer.export.file_filter"), extensions: [PROFILE_FILE_EXTENSION] }],
      });
    } catch (error) {
      setOutcome({ kind: "dialog_error", error });
      return;
    }
    if (!path) return;
    const opts: ExportOptions_Deserialize = {
      ...options,
      connection_ids: excluded.size === 0 ? null : selected.map((c) => c.config.id),
    };
    exportProfile.mutate(
      { opts, passphrase, path },
      {
        onSuccess: (count) => {
          setPassphrase("");
          setConfirm("");
          setOutcome({ kind: "done", count });
          exportProfile.reset();
        },
        onError: (error) => {
          setOutcome({ kind: "error", error });
          exportProfile.reset();
        },
      },
    );
  };

  return (
    <form className="grid gap-4" onSubmit={(e) => void submit(e)}>
      <fieldset className="grid gap-2">
        <legend className="mb-2 text-sm font-medium">{t("transfer.export.connections")}</legend>
        {connections.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t("transfer.export.no_connections")}</p>
        ) : (
          <>
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={excluded.size === 0}
                onChange={(e) =>
                  setExcluded(e.target.checked ? new Set() : new Set(connections.map((c) => c.config.id)))
                }
              />
              {t("transfer.export.select_all")}
            </label>
            <div className="ml-6 grid max-h-40 gap-1 overflow-y-auto">
              {connections.map((c) => (
                <label key={c.config.id} className="flex items-center gap-2 text-sm">
                  <input
                    type="checkbox"
                    checked={!excluded.has(c.config.id)}
                    onChange={(e) => toggle(c.config.id, e.target.checked)}
                  />
                  {c.config.name}
                </label>
              ))}
            </div>
          </>
        )}
        {noneSelected && connections.length > 0 ? (
          <p className="text-sm text-destructive">{t("transfer.export.none_selected")}</p>
        ) : null}
      </fieldset>

      <fieldset className="grid gap-2">
        <legend className="mb-2 text-sm font-medium">{t("transfer.export.options")}</legend>
        {OPTION_KEYS.map((key) => (
          <label key={key} className="flex items-center gap-2 text-sm has-disabled:opacity-50">
            <input
              type="checkbox"
              checked={options[key]}
              disabled={key === "embed_ssh_keys" && !options.include_secrets}
              onChange={(e) => setOption(key, e.target.checked)}
            />
            {t(`transfer.export.${key}`)}
          </label>
        ))}
        <p className="text-sm text-muted-foreground">{t("transfer.export.embed_ssh_keys_hint")}</p>
      </fieldset>

      <div className="grid gap-2">
        <Label htmlFor={`${id}-pass`}>{t("transfer.export.passphrase")}</Label>
        <Input
          id={`${id}-pass`}
          type="password"
          autoComplete="new-password"
          value={passphrase}
          onChange={(e) => setPassphrase(e.target.value)}
          aria-describedby={`${id}-strength`}
        />
        <StrengthMeter id={`${id}-strength`} strength={strength} />
      </div>
      <div className="grid gap-2">
        <Label htmlFor={`${id}-confirm`}>{t("transfer.export.passphrase_confirm")}</Label>
        <Input
          id={`${id}-confirm`}
          type="password"
          autoComplete="new-password"
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
        />
      </div>
      {tooShort || mismatch ? (
        <p className="text-sm text-destructive">
          {tooShort ? t("transfer.export.too_short", { min: MIN_EXPORT_PASSPHRASE_CHARS }) : t("transfer.export.mismatch")}
        </p>
      ) : null}
      <p className="rounded-md border border-amber-500/50 bg-amber-500/10 p-2 text-sm">
        {t("transfer.export.channel_reminder")}
      </p>

      {exportProfile.isPending ? <p className="text-sm text-muted-foreground">{t("transfer.export.running")}</p> : null}
      {outcome?.kind === "done" ? (
        <p role="status" className="text-sm">
          {t("transfer.export.done", { count: outcome.count })}
        </p>
      ) : null}
      {outcome?.kind === "error" || outcome?.kind === "dialog_error" ? (
        <p role="alert" className="text-sm text-destructive">
          {outcome.kind === "error" ? errorText(outcome.error) : dialogErrorText(t, outcome.error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="submit" disabled={!canSubmit}>
          {t("transfer.export.submit")}
        </Button>
      </DialogFooter>
    </form>
  );
}

const METER_COLORS = ["bg-red-600", "bg-orange-500", "bg-amber-500", "bg-lime-600", "bg-green-600"];

function StrengthMeter({ id, strength }: { id: string; strength: ReturnType<typeof usePassphraseStrength> }) {
  const { t } = useTranslation();
  const score = strength?.score ?? -1;
  const text = strength ? t("transfer.export.strength", { level: t(`transfer.export.strength_level.${strength.level}`) }) : "";
  return (
    <div className="grid gap-1">
      <div
        role="meter"
        aria-valuemin={0}
        aria-valuemax={4}
        aria-valuenow={Math.max(score, 0)}
        aria-valuetext={text}
        aria-labelledby={id}
        className="flex gap-1"
      >
        {[0, 1, 2, 3, 4].map((i) => (
          <span key={i} className={`h-1.5 flex-1 rounded-full ${i <= score ? METER_COLORS[score] : "bg-muted"}`} />
        ))}
      </div>
      <p id={id} className="min-h-5 text-xs text-muted-foreground">
        {text}
      </p>
    </div>
  );
}
