import { type FormEvent, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useErrorText } from "@/ipc/client";

/** A dialog asking for one name (create or rename something). */
export function NameDialog(props: {
  open: boolean;
  title: string;
  label: string;
  initial: string;
  submitLabel: string;
  pending: boolean;
  error: unknown;
  onSubmit: (name: string) => void;
  onOpenChange: (open: boolean) => void;
}) {
  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{props.title}</DialogTitle>
        </DialogHeader>
        {props.open ? <NameForm {...props} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function NameForm(props: Parameters<typeof NameDialog>[0]) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const [name, setName] = useState(props.initial);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    props.onSubmit(name);
  };
  return (
    <form className="grid gap-4" onSubmit={submit}>
      <div className="grid gap-2">
        <Label htmlFor={`${id}-name`}>{props.label}</Label>
        <Input id={`${id}-name`} value={name} onChange={(e) => setName(e.target.value)} autoFocus required />
      </div>
      {props.error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(props.error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={() => props.onOpenChange(false)}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={props.pending}>
          {props.submitLabel}
        </Button>
      </DialogFooter>
    </form>
  );
}
