import { type FormEvent, useEffect, useId, useRef, useState } from "react";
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
import { NativeSelect } from "@/components/ui/native-select";
import { useConnectionsUi } from "@/features/connections/connectionsStore";
import { useConnections } from "@/features/connections/queries";
import { useProfiles } from "@/features/profile/queries";
import type {
  ConflictResolution,
  ImportItem_Serialize,
  ImportOutcome,
  ImportSession_Serialize,
  NewProtectionInput,
} from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { openFileDialog } from "@/lib/fileDialog";
import { useUiStore } from "@/stores/ui";
import { PROFILE_FILE_EXTENSION, dialogErrorText, discardImport, useApplyImport, useReadImport } from "./queries";

/**
 * Import a `.ncprofile` file: choose it, enter its passphrase, review the
 * connections (resolving id conflicts), pick the target profile, see the result.
 */
export function ImportDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const { t } = useTranslation();
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("transfer.import.title")}</DialogTitle>
          <DialogDescription>{t("transfer.import.description")}</DialogDescription>
        </DialogHeader>
        {open ? <ImportFlow onClose={() => onOpenChange(false)} /> : null}
      </DialogContent>
    </Dialog>
  );
}

type Step =
  | { kind: "file"; error: unknown }
  | { kind: "preview"; session: ImportSession_Serialize }
  | { kind: "report"; outcome: ImportOutcome; needKey: KeyFix[] };

/** An imported connection whose SSH key file is not on this machine. */
interface KeyFix {
  item: ImportItem_Serialize;
  /** Imported under a new id: the dialog cannot point at it. */
  copied: boolean;
}

function ImportFlow({ onClose }: { onClose: () => void }) {
  const [path, setPath] = useState<string | null>(null);
  const [step, setStep] = useState<Step>({ kind: "file", error: null });
  // The token of a read file not yet handed to apply: the backend holds its
  // decrypted bundle until then, so closing the dialog discards it.
  const pendingToken = useRef<string | null>(null);
  useEffect(
    () => () => {
      if (pendingToken.current) discardImport(pendingToken.current);
      pendingToken.current = null;
    },
    [],
  );
  switch (step.kind) {
    case "file":
      return (
        <FileStep
          path={path}
          onPath={setPath}
          error={step.error}
          onRead={(session) => {
            pendingToken.current = session.token;
            setStep({ kind: "preview", session });
          }}
        />
      );
    case "preview":
      return (
        <PreviewStep
          session={step.session}
          // Apply consumes the token, whatever its outcome.
          onApplying={() => (pendingToken.current = null)}
          onDone={(outcome, needKey) => setStep({ kind: "report", outcome, needKey })}
          // The backend drops the bundle on any failed apply: the file must be read again.
          onFailed={(error) => setStep({ kind: "file", error })}
        />
      );
    case "report":
      return <ReportStep outcome={step.outcome} needKey={step.needKey} onClose={onClose} />;
  }
}

function FileStep(props: {
  path: string | null;
  onPath: (path: string) => void;
  error: unknown;
  onRead: (session: ImportSession_Serialize) => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const read = useReadImport();
  const [passphrase, setPassphrase] = useState("");
  // Copied out of the mutation, which is reset so it forgets the passphrase.
  const [readError, setReadError] = useState<unknown>(null);
  const [dialogError, setDialogError] = useState<unknown>(null);
  const error = readError ?? props.error;

  const choose = async () => {
    setDialogError(null);
    try {
      const picked = await openFileDialog({
        filters: [{ name: t("transfer.export.file_filter"), extensions: [PROFILE_FILE_EXTENSION] }],
      });
      if (picked !== null) props.onPath(picked);
    } catch (e) {
      setDialogError(e);
    }
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!props.path || passphrase === "") return;
    setReadError(null);
    read.mutate(
      { path: props.path, passphrase },
      {
        onSuccess: (session) => {
          setPassphrase("");
          read.reset();
          props.onRead(session);
        },
        onError: (e) => {
          setPassphrase("");
          setReadError(e);
          read.reset();
        },
      },
    );
  };

  return (
    <form className="grid gap-4" onSubmit={submit}>
      <div className="grid gap-2">
        <Label id={`${id}-file`}>{t("transfer.import.file")}</Label>
        <div className="flex items-center gap-2" aria-labelledby={`${id}-file`} role="group">
          <Button type="button" variant="outline" size="sm" onClick={() => void choose()}>
            {t("transfer.import.choose_file")}
          </Button>
          <span className="truncate text-sm text-muted-foreground">{props.path ?? t("transfer.import.no_file")}</span>
        </div>
      </div>
      <div className="grid gap-2">
        <Label htmlFor={`${id}-pass`}>{t("transfer.import.passphrase")}</Label>
        <Input
          id={`${id}-pass`}
          type="password"
          autoComplete="off"
          value={passphrase}
          onChange={(e) => setPassphrase(e.target.value)}
        />
      </div>
      {read.isPending ? <p className="text-sm text-muted-foreground">{t("transfer.import.reading")}</p> : null}
      {error || dialogError ? (
        <p role="alert" className="text-sm text-destructive">
          {dialogError ? dialogErrorText(t, dialogError) : errorText(error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="submit" disabled={!props.path || passphrase === "" || read.isPending}>
          {t("transfer.import.read")}
        </Button>
      </DialogFooter>
    </form>
  );
}

const RESOLUTIONS: ConflictResolution[] = ["skip", "overwrite", "copy"];

type Target = "current" | "new";
type Protection = "os" | "passphrase";

function PreviewStep(props: {
  session: ImportSession_Serialize;
  onApplying: () => void;
  onDone: (outcome: ImportOutcome, needKey: KeyFix[]) => void;
  onFailed: (error: unknown) => void;
}) {
  const { t } = useTranslation();
  const id = useId();
  const { data: profiles } = useProfiles();
  const apply = useApplyImport();
  const items = props.session.preview.items;
  const active = profiles?.profiles.find((p) => p.id === profiles.active) ?? null;
  const keychain = profiles?.os_keychain_available ?? false;

  const [chosenTarget, setTarget] = useState<Target | null>(null);
  const target: Target = chosenTarget ?? (profiles?.active ? "current" : "new");
  const [resolutions, setResolutions] = useState<Record<string, ConflictResolution>>(() =>
    Object.fromEntries(items.filter((i) => i.conflict).map((i) => [i.connection_id, "skip" as const])),
  );
  const [applyAll, setApplyAll] = useState<ConflictResolution>("skip");
  const [name, setName] = useState(props.session.profile_name);
  const [chosenProtection, setProtection] = useState<Protection | null>(null);
  const protection: Protection = keychain ? (chosenProtection ?? "os") : "passphrase";
  const [passphrase, setPassphrase] = useState("");
  const [confirm, setConfirm] = useState("");

  const conflicts = target === "current" && items.some((i) => i.conflict);
  const newProfileReady =
    name.trim() !== "" && (protection === "os" || (passphrase !== "" && passphrase === confirm));
  const canSubmit = !apply.isPending && (target === "current" ? active !== null : newProfileReady);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!canSubmit) return;
    const newProtection: NewProtectionInput = protection === "os" ? { kind: "os" } : { kind: "passphrase", passphrase };
    const sent = target === "current" ? resolutions : {};
    props.onApplying();
    // What happens to each connection: only conflicts in the open profile can be skipped or copied.
    const outcome = (i: ImportItem_Serialize) => (target === "current" && i.conflict ? (sent[i.connection_id] ?? "skip") : "new");
    const needKey = items
      .filter((i) => i.missing_ssh_key_path && outcome(i) !== "skip")
      .map((item) => ({ item, copied: outcome(item) === "copy" }));
    apply.mutate(
      {
        token: props.session.token,
        target: target === "current" ? { kind: "current" } : { kind: "new_profile", name: name.trim(), protection: newProtection },
        resolutions: sent,
      },
      {
        onSuccess: (outcome) => props.onDone(outcome, needKey),
        onError: props.onFailed,
        onSettled: () => {
          setPassphrase("");
          setConfirm("");
          apply.reset();
        },
      },
    );
  };

  return (
    <form className="grid gap-4" onSubmit={submit}>
      <div className="grid gap-2">
        <Label id={`${id}-preview`}>{t("transfer.import.preview")}</Label>
        <div className="max-h-64 overflow-auto rounded-md border">
          <table className="w-full text-sm" aria-labelledby={`${id}-preview`}>
            <thead className="sticky top-0 bg-background text-left text-muted-foreground">
              <tr>
                <th className="px-2 py-1 font-medium">{t("transfer.import.column_name")}</th>
                <th className="px-2 py-1 font-medium">{t("transfer.import.column_status")}</th>
                {conflicts ? <th className="px-2 py-1 font-medium">{t("transfer.import.column_resolution")}</th> : null}
              </tr>
            </thead>
            <tbody>
              {items.map((item) => (
                <tr key={item.connection_id} className="border-t align-top">
                  <td className="px-2 py-1">
                    <div>{item.name}</div>
                    {item.missing_ssh_key_path ? (
                      <div className="text-xs text-amber-700 dark:text-amber-400">
                        {t("transfer.import.missing_key")}{" "}
                        <span className="break-all">
                          {t("transfer.import.missing_key_path", { path: item.missing_ssh_key_path })}
                        </span>
                      </div>
                    ) : null}
                  </td>
                  <td className="px-2 py-1 whitespace-nowrap">
                    {target === "current" && item.conflict ? t("transfer.import.status_conflict") : t("transfer.import.status_new")}
                  </td>
                  {conflicts ? (
                    <td className="px-2 py-1">
                      {item.conflict ? (
                        <NativeSelect
                          aria-label={t("transfer.import.resolution_for", { name: item.name })}
                          value={resolutions[item.connection_id] ?? "skip"}
                          onChange={(e) =>
                            setResolutions((r) => ({ ...r, [item.connection_id]: e.target.value as ConflictResolution }))
                          }
                        >
                          <ResolutionOptions />
                        </NativeSelect>
                      ) : null}
                    </td>
                  ) : null}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {conflicts ? (
          <div className="flex items-center gap-2">
            <NativeSelect
              className="w-auto"
              aria-label={t("transfer.import.apply_all_label")}
              value={applyAll}
              onChange={(e) => setApplyAll(e.target.value as ConflictResolution)}
            >
              <ResolutionOptions />
            </NativeSelect>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => setResolutions((r) => Object.fromEntries(Object.keys(r).map((k) => [k, applyAll])))}
            >
              {t("transfer.import.apply_all")}
            </Button>
          </div>
        ) : null}
      </div>

      <fieldset className="grid gap-2">
        <legend className="mb-2 text-sm font-medium">{t("transfer.import.target")}</legend>
        <label className="flex items-center gap-2 text-sm has-disabled:opacity-50">
          <input
            type="radio"
            name={`${id}-target`}
            checked={target === "current"}
            disabled={!active}
            onChange={() => setTarget("current")}
          />
          {active ? t("transfer.import.target_current", { name: active.name }) : t("transfer.import.target_current_none")}
        </label>
        <label className="flex items-center gap-2 text-sm">
          <input type="radio" name={`${id}-target`} checked={target === "new"} onChange={() => setTarget("new")} />
          {t("transfer.import.target_new")}
        </label>
      </fieldset>

      {target === "new" ? (
        <div className="grid gap-4 rounded-md border p-3">
          <div className="grid gap-2">
            <Label htmlFor={`${id}-name`}>{t("transfer.import.new_name")}</Label>
            <Input id={`${id}-name`} value={name} onChange={(e) => setName(e.target.value)} />
          </div>
          <fieldset className="grid gap-2">
            <legend className="mb-2 text-sm font-medium">{t("profile.create.protection")}</legend>
            <label className="flex items-center gap-2 text-sm has-disabled:opacity-50">
              <input
                type="radio"
                name={`${id}-protection`}
                checked={protection === "os"}
                disabled={!keychain}
                onChange={() => setProtection("os")}
              />
              {t("profile.create.protection_os")}
            </label>
            <label className="flex items-center gap-2 text-sm">
              <input
                type="radio"
                name={`${id}-protection`}
                checked={protection === "passphrase"}
                onChange={() => setProtection("passphrase")}
              />
              {t("profile.create.protection_passphrase")}
            </label>
            {profiles && !keychain ? (
              <p className="text-sm text-muted-foreground">{t("profile.create.keychain_unavailable")}</p>
            ) : null}
          </fieldset>
          {protection === "passphrase" ? (
            <>
              <div className="grid gap-2">
                <Label htmlFor={`${id}-master`}>{t("profile.create.passphrase")}</Label>
                <Input
                  id={`${id}-master`}
                  type="password"
                  autoComplete="new-password"
                  value={passphrase}
                  onChange={(e) => setPassphrase(e.target.value)}
                />
                <p className="text-sm text-muted-foreground">{t("profile.create.passphrase_hint")}</p>
              </div>
              <div className="grid gap-2">
                <Label htmlFor={`${id}-master-confirm`}>{t("profile.create.passphrase_confirm")}</Label>
                <Input
                  id={`${id}-master-confirm`}
                  type="password"
                  autoComplete="new-password"
                  value={confirm}
                  onChange={(e) => setConfirm(e.target.value)}
                />
              </div>
              {confirm !== "" && passphrase !== confirm ? (
                <p className="text-sm text-destructive">{t("profile.create.passphrase_mismatch")}</p>
              ) : null}
            </>
          ) : null}
        </div>
      ) : null}

      {apply.isPending ? <p className="text-sm text-muted-foreground">{t("transfer.import.applying")}</p> : null}
      <DialogFooter>
        <Button type="submit" disabled={!canSubmit}>
          {t("transfer.import.submit")}
        </Button>
      </DialogFooter>
    </form>
  );
}

function ResolutionOptions() {
  const { t } = useTranslation();
  return RESOLUTIONS.map((r) => (
    <option key={r} value={r}>
      {t(`transfer.import.resolution.${r}`)}
    </option>
  ));
}

const REPORT_KEYS = ["imported", "overwritten", "copied", "skipped"] as const;

function ReportStep(props: { outcome: ImportOutcome; needKey: KeyFix[]; onClose: () => void }) {
  const { t } = useTranslation();
  const { report, closed } = props.outcome;
  const connections = useConnections().data ?? [];
  const openForm = useConnectionsUi((s) => s.openForm);

  const chooseKey = (item: ImportItem_Serialize) => {
    const connection = connections.find((c) => c.config.id === item.connection_id);
    if (!connection) return;
    // The connection form is the only dialog left open.
    props.onClose();
    useUiStore.getState().setSettingsOpen(false);
    openForm({ mode: "edit", connection });
  };

  return (
    <div className="grid gap-4">
      <div role="status" className="grid gap-1">
        <p className="text-sm font-medium">{t("transfer.import.report.title")}</p>
        <ul className="list-disc pl-5 text-sm">
          {REPORT_KEYS.filter((k) => report[k] > 0 || k === "imported").map((k) => (
            <li key={k}>{t(`transfer.import.report.${k}`, { count: report[k] })}</li>
          ))}
        </ul>
        {closed.length > 0 ? <p className="text-sm">{t("transfer.import.report.closed", { count: closed.length })}</p> : null}
      </div>
      {props.needKey.length > 0 ? (
        <div className="grid gap-2">
          <p className="text-sm">{t("transfer.import.fix_keys")}</p>
          <ul className="grid gap-1">
            {props.needKey.map(({ item, copied }) => {
              return (
                <li key={item.connection_id} className="flex items-center gap-2 text-sm">
                  <span className="text-amber-700 dark:text-amber-400">{t("transfer.import.missing_key")}</span>
                  <span className="font-medium">{item.name}</span>
                  {copied ? (
                    <span className="text-muted-foreground">{t("transfer.import.copy_fix_hint")}</span>
                  ) : (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="ml-auto"
                      aria-label={t("transfer.import.choose_key", { name: item.name })}
                      disabled={!connections.some((c) => c.config.id === item.connection_id)}
                      onClick={() => chooseKey(item)}
                    >
                      {t("transfer.import.choose_key_short")}
                    </Button>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      ) : null}
      <DialogFooter>
        <Button type="button" onClick={props.onClose}>
          {t("common.close")}
        </Button>
      </DialogFooter>
    </div>
  );
}
