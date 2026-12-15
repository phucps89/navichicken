import { type FormEvent, type ReactNode, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type { ConnectionView_Serialize, IpcBytes, KeyEntry, KeyType, KvOp_Deserialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { type BytesMode, bytesToDisplay, readBytes, sameBytes, toEditable } from "./bytes";
import { BytesModeSelect, escapeErrorText, ttlMs, useApplyOp } from "./NewKeyDialog";
import { useRedisKeyInfo } from "./queries";

/** A key type's name as the UI shows it (module types keep their own name). */
export function keyTypeLabel(t: (key: string) => string, type: KeyType): string {
  return type.t === "other" ? type.v : t(`redis.type.${type.t}`);
}

/**
 * The selected key: its type, length, encoding, memory and TTL
 * (`redis_key_info`), with Set TTL / Remove TTL, Rename, Delete and Refresh.
 * Every action sends `entry.key`, the scan's own bytes. Writes go through
 * the safety gate (`redis_apply`), which may ask to confirm or refuse.
 */
export function KeyHeader({
  connection,
  db,
  entry,
  onRenamed,
  onDeleted,
}: {
  connection: ConnectionView_Serialize;
  db: number;
  entry: KeyEntry;
  /** The key now has the name `newKey`. */
  onRenamed: (newKey: IpcBytes) => void;
  onDeleted: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const info = useRedisKeyInfo(connection.config.id, db, entry.key);
  const apply = useApplyOp(connection, db);
  const [ttl, setTtl] = useState("");
  const [ttlInvalid, setTtlInvalid] = useState(false);
  const [failure, setFailure] = useState<unknown>(null);
  const [pending, setPending] = useState(false);
  const [renaming, setRenaming] = useState(false);

  const data = info.data;
  const gone = data === null;
  const display = bytesToDisplay(entry.key);

  /** Applies `op`; once it ran, `after`. A refused or failed op shows its error. */
  const run = async (op: KvOp_Deserialize, after: () => unknown) => {
    if (pending) return;
    setFailure(null);
    setPending(true);
    try {
      if ((await apply(op)) !== null) await after();
    } catch (e) {
      setFailure(e);
    } finally {
      setPending(false);
    }
  };

  const setExpiry = (e: FormEvent) => {
    e.preventDefault();
    const ms = ttlMs(ttl);
    setTtlInvalid(ms === null);
    if (ms === null) return;
    void run({ t: "expire", v: { key: entry.key, ttl_ms: ms } }, () => {
      setTtl("");
      return info.refetch();
    });
  };

  const rename = async (newKey: IpcBytes) => {
    if ((await apply({ t: "rename", v: { key: entry.key, new_key: newKey } })) === null) return;
    setRenaming(false);
    onRenamed(newKey);
  };

  return (
    <section aria-label={t("redis.key.details")} className="grid gap-3 p-3">
      <div className="flex items-center gap-2">
        <h2 className="min-w-0 flex-1 truncate font-mono text-sm font-semibold" title={display}>
          {display}
        </h2>
        <Button type="button" variant="outline" size="sm" disabled={pending || gone} onClick={() => setRenaming(true)}>
          {t("redis.key.rename")}
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={pending || gone}
          onClick={() => void run({ t: "delete", v: { keys: [entry.key] } }, onDeleted)}
        >
          {t("redis.key.delete")}
        </Button>
        <Button type="button" variant="outline" size="sm" disabled={info.isFetching} onClick={() => void info.refetch()}>
          {t("redis.key.refresh")}
        </Button>
      </div>

      {info.isError ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(info.error)}
        </p>
      ) : data === undefined ? (
        <p className="text-sm text-muted-foreground">{t("redis.key.loading")}</p>
      ) : data === null ? (
        <p role="status" className="text-sm text-muted-foreground">
          {t("redis.key.gone")}
        </p>
      ) : (
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
          <Field label={t("redis.key.type")}>{keyTypeLabel(t, data.key_type)}</Field>
          <Field label={t("redis.key.length")}>{data.length}</Field>
          <Field label={t("redis.key.encoding")}>{data.encoding ?? t("redis.key.unknown")}</Field>
          <Field label={t("redis.key.memory")}>
            {data.memory_bytes === null ? t("redis.key.unknown") : t("redis.key.bytes", { count: data.memory_bytes })}
          </Field>
          <Field label={t("redis.key.ttl")}>
            {data.ttl_ms === null ? t("redis.key.no_ttl") : t("redis.key.ttl_seconds", { count: Math.ceil(data.ttl_ms / 1000) })}
          </Field>
        </dl>
      )}

      <form className="flex items-end gap-2" onSubmit={setExpiry}>
        <div className="grid gap-1">
          <Label htmlFor={`${id}-ttl`}>{t("redis.key.ttl_input")}</Label>
          <Input
            id={`${id}-ttl`}
            className="w-32"
            inputMode="numeric"
            value={ttl}
            onChange={(e) => setTtl(e.target.value)}
            aria-invalid={ttlInvalid || undefined}
            aria-describedby={ttlInvalid ? `${id}-ttl-error` : undefined}
          />
        </div>
        <Button type="submit" size="sm" disabled={pending || gone}>
          {t("redis.key.set_ttl")}
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={pending || !data || data.ttl_ms === null}
          onClick={() => void run({ t: "persist", v: { key: entry.key } }, () => info.refetch())}
        >
          {t("redis.key.remove_ttl")}
        </Button>
      </form>
      {ttlInvalid ? (
        <p id={`${id}-ttl-error`} className="text-xs text-destructive">
          {t("redis.key.ttl_invalid")}
        </p>
      ) : null}
      {failure ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(failure)}
        </p>
      ) : null}

      <RenameDialog open={renaming} onOpenChange={setRenaming} current={entry.key} onRename={rename} />
    </section>
  );
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-mono">{children}</dd>
    </>
  );
}

/**
 * Asks for a key's new name. It starts with the current name: as text for
 * plain UTF-8, escaped when it needs escapes or is not UTF-8 ([`toEditable`]). `onRename` throws when the rename failed
 * (e.g. `redis.key_exists`): the error is shown and the dialog stays.
 */
function RenameDialog(props: { open: boolean; onOpenChange: (open: boolean) => void; current: IpcBytes; onRename: (newKey: IpcBytes) => Promise<void> }) {
  const { t } = useTranslation();
  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("redis.key.rename_title")}</DialogTitle>
        </DialogHeader>
        {props.open ? <RenameForm {...props} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function RenameForm({ onOpenChange, current, onRename }: Parameters<typeof RenameDialog>[0]) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const [mode, setMode] = useState<BytesMode>(() => toEditable(current).mode);
  const [name, setName] = useState(() => toEditable(current).text);
  const [failure, setFailure] = useState<unknown>(null);
  const [pending, setPending] = useState(false);
  const read = readBytes(name, mode);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!read.bytes || pending) return;
    if (sameBytes(read.bytes, current)) return onOpenChange(false);
    setFailure(null);
    setPending(true);
    try {
      await onRename(read.bytes);
    } catch (err) {
      setFailure(err);
    } finally {
      setPending(false);
    }
  };

  return (
    <form className="grid gap-4" onSubmit={(e) => void submit(e)}>
      <div className="grid gap-2">
        <Label htmlFor={`${id}-mode`}>{t("redis.bytes.mode")}</Label>
        <BytesModeSelect id={`${id}-mode`} value={mode} onChange={setMode} />
      </div>
      {mode === "escaped" ? <p className="text-xs text-muted-foreground">{t("redis.bytes.escaped_help")}</p> : null}
      <div className="grid gap-2">
        <Label htmlFor={`${id}-name`}>{t("redis.key.rename_to")}</Label>
        <Input
          id={`${id}-name`}
          className="font-mono"
          value={name}
          onChange={(e) => setName(e.target.value)}
          aria-invalid={read.error ? true : undefined}
          aria-describedby={read.error ? `${id}-error` : undefined}
          autoFocus
        />
        {read.error ? (
          <p id={`${id}-error`} className="text-xs text-destructive">
            {escapeErrorText(t, read.error)}
          </p>
        ) : null}
      </div>
      {failure ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(failure)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={pending || read.error !== null}>
          {t("redis.key.rename_submit")}
        </Button>
      </DialogFooter>
    </form>
  );
}
