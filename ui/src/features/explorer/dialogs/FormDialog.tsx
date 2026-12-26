import { type FormEvent, type ReactNode, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { DialogFooter } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import type { DataSourceKind } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { useSchemaDialogs } from "../schemaActions";

/** What the server keeps of a new name, as the backend checks it: bytes on PostgreSQL, characters on MySQL. */
const NAME_LIMIT = { Postgres: 63, MySql: 64 } as const;

export function nameTooLong(kind: DataSourceKind, name: string): boolean {
  return kind === "Postgres" ? new TextEncoder().encode(name).length > NAME_LIMIT.Postgres : [...name].length > NAME_LIMIT.MySql;
}

export function NameField(props: { kind: DataSourceKind; label: string; value: string; onChange: (value: string) => void }) {
  const { t } = useTranslation();
  const id = useId();
  const pg = props.kind === "Postgres";
  const long = nameTooLong(props.kind, props.value);
  return (
    <div className="grid gap-2">
      <Label htmlFor={id}>{props.label}</Label>
      <Input
        id={id}
        value={props.value}
        onChange={(e) => props.onChange(e.target.value)}
        aria-invalid={long || undefined}
        aria-describedby={`${id}-hint`}
        autoFocus
        autoComplete="off"
        autoCapitalize="off"
        spellCheck={false}
      />
      <p id={`${id}-hint`} className="text-xs text-muted-foreground">
        {t(pg ? "schema_dialogs.name_limit_pg" : "schema_dialogs.name_limit_mysql")}
      </p>
      {long ? (
        <p role="alert" className="text-sm text-destructive">
          {t("errors.ddl.name_too_long", { name: props.value, max: pg ? NAME_LIMIT.Postgres : NAME_LIMIT.MySql })}
        </p>
      ) : null}
    </div>
  );
}

/** A labelled select; `empty` adds a first option with value `""`. */
export function SelectField(props: {
  label: string;
  value: string;
  options: string[];
  empty?: string;
  onChange: (value: string) => void;
}) {
  const id = useId();
  return (
    <div className="grid gap-2">
      <Label htmlFor={id}>{props.label}</Label>
      <NativeSelect id={id} value={props.value} onChange={(e) => props.onChange(e.target.value)}>
        {props.empty === undefined ? null : <option value="">{props.empty}</option>}
        {props.options.map((o) => (
          <option key={o} value={o}>
            {o}
          </option>
        ))}
      </NativeSelect>
    </div>
  );
}

/**
 * The form of an explorer dialog. `onSubmit` resolves `true` once it ran (the
 * dialog closes), `false` when the gate blocked it or the user cancelled; its
 * error is shown here.
 */
export function SchemaForm(props: { submitLabel: string; disabled?: boolean; onSubmit: () => Promise<boolean>; children: ReactNode }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const show = useSchemaDialogs((s) => s.show);
  const [error, setError] = useState<unknown>(null);
  const [pending, setPending] = useState(false);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (pending || props.disabled) return;
    setError(null);
    setPending(true);
    try {
      if (await props.onSubmit()) show(null);
    } catch (err) {
      setError(err);
    } finally {
      setPending(false);
    }
  };
  return (
    <form className="grid gap-4" onSubmit={(e) => void submit(e)}>
      {props.children}
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={() => show(null)}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={pending || props.disabled}>
          {props.submitLabel}
        </Button>
      </DialogFooter>
    </form>
  );
}
