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
import type { ProfileMeta } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { useOpenProfile } from "./queries";

/** Asks for the master passphrase of a passphrase-protected profile and opens it. */
export function UnlockDialog({ profile, onOpenChange }: { profile: ProfileMeta | null; onOpenChange: (open: boolean) => void }) {
  const { t } = useTranslation();
  return (
    <Dialog open={profile !== null} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("profile.unlock.title")}</DialogTitle>
          <DialogDescription>{t("profile.unlock.description", { name: profile?.name ?? "" })}</DialogDescription>
        </DialogHeader>
        {profile ? <UnlockForm key={profile.id} profile={profile} onDone={() => onOpenChange(false)} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function UnlockForm({ profile, onDone }: { profile: ProfileMeta; onDone: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const open = useOpenProfile();
  const [passphrase, setPassphrase] = useState("");

  const submit = (e: FormEvent) => {
    e.preventDefault();
    open.mutate({ id: profile.id, passphrase }, { onSuccess: onDone, onError: () => setPassphrase("") });
  };

  return (
    <form className="grid gap-4" onSubmit={submit}>
      <div className="grid gap-2">
        <Label htmlFor={`${id}-pass`}>{t("profile.unlock.passphrase")}</Label>
        <Input
          id={`${id}-pass`}
          type="password"
          autoComplete="current-password"
          value={passphrase}
          onChange={(e) => setPassphrase(e.target.value)}
          autoFocus
          required
        />
      </div>
      {open.error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(open.error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="submit" disabled={open.isPending}>
          {t("profile.unlock.submit")}
        </Button>
      </DialogFooter>
    </form>
  );
}
