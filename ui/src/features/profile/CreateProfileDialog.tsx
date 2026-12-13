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
import { useErrorText } from "@/ipc/client";
import { useCreateProfile, useProfiles } from "./queries";

type Protection = "os" | "passphrase";

/** New profile: a name and how its key is protected (OS keychain or a passphrase). */
export function CreateProfileDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const { t } = useTranslation();
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("profile.create.title")}</DialogTitle>
          <DialogDescription>{t("profile.create.description")}</DialogDescription>
        </DialogHeader>
        {open ? <CreateProfileForm onDone={() => onOpenChange(false)} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function CreateProfileForm({ onDone }: { onDone: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const { data: profiles } = useProfiles();
  const create = useCreateProfile();
  const keychain = profiles?.os_keychain_available ?? false;
  const [name, setName] = useState("");
  // `null` = not chosen yet: follows what the machine supports.
  const [chosen, setChosen] = useState<Protection | null>(null);
  const [passphrase, setPassphrase] = useState("");
  const [confirm, setConfirm] = useState("");
  const [mismatch, setMismatch] = useState(false);
  const protection: Protection = keychain ? (chosen ?? "os") : "passphrase";

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (protection === "passphrase" && passphrase !== confirm) {
      setMismatch(true);
      return;
    }
    setMismatch(false);
    create.mutate(
      { name, protection: protection === "os" ? { kind: "os" } : { kind: "passphrase", passphrase } },
      { onSuccess: onDone },
    );
  };

  return (
    <form className="grid gap-4" onSubmit={submit}>
      <div className="grid gap-2">
        <Label htmlFor={`${id}-name`}>{t("profile.create.name")}</Label>
        <Input id={`${id}-name`} value={name} onChange={(e) => setName(e.target.value)} autoFocus required />
      </div>
      <fieldset className="grid gap-2" disabled={!profiles}>
        <legend className="mb-2 text-sm font-medium">{t("profile.create.protection")}</legend>
        <label className="flex items-center gap-2 text-sm has-disabled:opacity-50">
          <input
            type="radio"
            name={`${id}-protection`}
            checked={protection === "os"}
            disabled={!keychain}
            onChange={() => setChosen("os")}
          />
          {t("profile.create.protection_os")}
        </label>
        <label className="flex items-center gap-2 text-sm">
          <input
            type="radio"
            name={`${id}-protection`}
            checked={protection === "passphrase"}
            onChange={() => setChosen("passphrase")}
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
            <Label htmlFor={`${id}-pass`}>{t("profile.create.passphrase")}</Label>
            <Input
              id={`${id}-pass`}
              type="password"
              autoComplete="new-password"
              value={passphrase}
              onChange={(e) => setPassphrase(e.target.value)}
              required
            />
            <p className="text-sm text-muted-foreground">{t("profile.create.passphrase_hint")}</p>
          </div>
          <div className="grid gap-2">
            <Label htmlFor={`${id}-confirm`}>{t("profile.create.passphrase_confirm")}</Label>
            <Input
              id={`${id}-confirm`}
              type="password"
              autoComplete="new-password"
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              required
            />
          </div>
        </>
      ) : null}
      {mismatch || create.error ? (
        <p role="alert" className="text-sm text-destructive">
          {mismatch ? t("profile.create.passphrase_mismatch") : errorText(create.error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="submit" disabled={create.isPending || !profiles}>
          {t("profile.create.submit")}
        </Button>
      </DialogFooter>
    </form>
  );
}
