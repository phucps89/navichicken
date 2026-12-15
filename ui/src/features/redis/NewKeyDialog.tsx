import type { TFunction } from "i18next";
import { X } from "lucide-react";
import { type FormEvent, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useGatedCall } from "@/features/safety/useGatedCall";
import { commands, type ConnectionView_Serialize, type IpcBytes, type KeyEntry, type KvOp_Deserialize, type NewKeyValue } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { type BytesMode, type EscapeError, readBytes } from "./bytes";

/** The message for an escaped text that cannot be read. */
export function escapeErrorText(t: TFunction, e: EscapeError): string {
  return t(`redis.bytes.error.${e.reason}`, { position: e.position });
}

/** Picks how typed text becomes bytes (text as is, or redis-cli escapes). */
export function BytesModeSelect(props: { id: string; value: BytesMode; onChange: (mode: BytesMode) => void }) {
  const { t } = useTranslation();
  return (
    <NativeSelect id={props.id} value={props.value} onChange={(e) => props.onChange(e.target.value as BytesMode)}>
      <option value="text">{t("redis.bytes.text")}</option>
      <option value="escaped">{t("redis.bytes.escaped")}</option>
    </NativeSelect>
  );
}

/**
 * A TTL typed in seconds, in milliseconds: a whole number above 0 (and
 * small enough to stay exact); `null` otherwise.
 */
export function ttlMs(text: string): number | null {
  const s = text.trim();
  if (!/^\d+$/.test(s)) return null;
  const ms = Number(s) * 1000;
  return ms > 0 && Number.isSafeInteger(ms) ? ms : null;
}

/** `redis_apply` behind the safety gate, for `connection`'s database `db`. */
export function useApplyOp(connection: ConnectionView_Serialize, db: number) {
  return useGatedCall(
    (token, op: KvOp_Deserialize) => call(commands.redisApply(connection.config.id, db, op, token)),
    connection,
  );
}

const TYPES = ["string", "hash", "list", "set", "zset", "stream"] as const;
type NewKeyType = (typeof TYPES)[number];
type Column = "field" | "value" | "element" | "member" | "score";
/** The columns each row of a collection type takes. */
const COLUMNS: Record<Exclude<NewKeyType, "string">, Column[]> = {
  hash: ["field", "value"],
  list: ["element"],
  set: ["member"],
  zset: ["member", "score"],
  stream: ["field", "value"],
};
/** What ZADD reads as a score: a number, or ±inf. */
export const SCORE = /^[+-]?(inf|(\d+\.?\d*|\.\d+)(e[+-]?\d+)?)$/i;

/**
 * Creates a key (`KvOp::Create`, which refuses an existing name): its name
 * (text or escaped bytes), type, first value(s) and an optional TTL. The
 * input mode applies to the name and every value; scores are text.
 */
export function NewKeyDialog(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  connection: ConnectionView_Serialize;
  db: number;
  /** The key was created; the dialog closes. */
  onCreated: (entry: KeyEntry) => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{t("redis.new_key.title")}</DialogTitle>
        </DialogHeader>
        {props.open ? <NewKeyForm {...props} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function NewKeyForm({ onOpenChange, connection, db, onCreated }: Parameters<typeof NewKeyDialog>[0]) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const apply = useApplyOp(connection, db);
  const [mode, setMode] = useState<BytesMode>("text");
  const [name, setName] = useState("");
  const [type, setType] = useState<NewKeyType>("string");
  const [value, setValue] = useState("");
  const [rows, setRows] = useState<string[][]>([[]]);
  const [ttl, setTtl] = useState("");
  /** A message about the form, or the error the gate or server returned. */
  const [error, setError] = useState<{ message: string } | { failure: unknown } | null>(null);
  const [pending, setPending] = useState(false);

  const nameRead = readBytes(name, mode);
  const columns = type === "string" ? [] : COLUMNS[type];
  const colLabel = (c: Column) => t(`redis.new_key.col.${c}`);
  const cellLabel = (c: Column, row: number) => t("redis.new_key.cell", { column: colLabel(c), row: row + 1 });

  const changeType = (next: NewKeyType) => {
    setType(next);
    setRows([[]]);
  };
  const setCell = (r: number, c: number, text: string) =>
    setRows((rs) =>
      rs.map((row, i) => {
        if (i !== r) return row;
        const next = [...row];
        next[c] = text;
        return next;
      }),
    );

  /** The value to create, or the message saying what is wrong. */
  const buildValue = (): NewKeyValue | string => {
    const bytes = (text: string, field: string): IpcBytes | string => {
      const read = readBytes(text, mode);
      return read.bytes ?? t("redis.new_key.value_error", { field, message: escapeErrorText(t, read.error) });
    };
    if (type === "string") {
      const v = bytes(value, t("redis.new_key.value"));
      return typeof v === "string" ? v : { t: "string", v };
    }
    const cells: (IpcBytes | string)[][] = [];
    for (const [r, row] of rows.entries()) {
      const out: (IpcBytes | string)[] = [];
      for (const [c, column] of columns.entries()) {
        const text = row[c] ?? "";
        if (column === "score") {
          if (!SCORE.test(text.trim())) return t("redis.new_key.score_invalid", { row: r + 1 });
          out.push(text.trim());
        } else {
          const v = bytes(text, cellLabel(column, r));
          if (typeof v === "string") return v;
          out.push(v);
        }
      }
      cells.push(out);
    }
    const pairs = cells as [IpcBytes, IpcBytes][];
    switch (type) {
      case "hash":
      case "stream":
        return { t: type, v: pairs };
      case "zset":
        return { t: "zset", v: cells as [IpcBytes, string][] };
      case "list":
      case "set":
        return { t: type, v: cells.map((row) => row[0] as IpcBytes) };
    }
  };

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (pending) return;
    if (nameRead.error) return setError({ message: escapeErrorText(t, nameRead.error) });
    const key = nameRead.bytes;
    // Canonical bytes: no bytes at all is the empty text.
    if (key.t === "utf8" && key.v === "") {
      return setError({ message: t("redis.new_key.key_required") });
    }
    const ttlText = ttl.trim();
    const ttl_ms = ttlText === "" ? null : ttlMs(ttlText);
    if (ttlText !== "" && ttl_ms === null) return setError({ message: t("redis.key.ttl_invalid") });
    const built = buildValue();
    if (typeof built === "string") return setError({ message: built });
    setError(null);
    setPending(true);
    try {
      const done = await apply({ t: "create", v: { key, value: built, ttl_ms } });
      if (done !== null) {
        onCreated({ key, key_type: { t: type } });
        onOpenChange(false);
      }
    } catch (err) {
      setError({ failure: err });
    } finally {
      setPending(false);
    }
  };

  return (
    <form className="grid gap-4" onSubmit={(e) => void submit(e)}>
      <div className="grid grid-cols-2 gap-3">
        <div className="grid gap-2">
          <Label htmlFor={`${id}-mode`}>{t("redis.bytes.mode")}</Label>
          <BytesModeSelect id={`${id}-mode`} value={mode} onChange={setMode} />
        </div>
        <div className="grid gap-2">
          <Label htmlFor={`${id}-type`}>{t("redis.new_key.type")}</Label>
          <NativeSelect id={`${id}-type`} value={type} onChange={(e) => changeType(e.target.value as NewKeyType)}>
            {TYPES.map((k) => (
              <option key={k} value={k}>
                {t(`redis.type.${k}`)}
              </option>
            ))}
          </NativeSelect>
        </div>
      </div>
      {mode === "escaped" ? <p className="text-xs text-muted-foreground">{t("redis.bytes.escaped_help")}</p> : null}
      <div className="grid gap-2">
        <Label htmlFor={`${id}-name`}>{t("redis.new_key.name")}</Label>
        <Input
          id={`${id}-name`}
          className="font-mono"
          value={name}
          onChange={(e) => setName(e.target.value)}
          aria-invalid={nameRead.error ? true : undefined}
          aria-describedby={nameRead.error ? `${id}-name-error` : undefined}
          autoFocus
        />
        {nameRead.error ? (
          <p id={`${id}-name-error`} className="text-xs text-destructive">
            {escapeErrorText(t, nameRead.error)}
          </p>
        ) : null}
      </div>
      {type === "string" ? (
        <div className="grid gap-2">
          <Label htmlFor={`${id}-value`}>{t("redis.new_key.value")}</Label>
          <Textarea id={`${id}-value`} className="font-mono" value={value} onChange={(e) => setValue(e.target.value)} rows={4} />
        </div>
      ) : (
        <div className="grid gap-2">
          <div className="flex gap-2 text-sm font-medium">
            {columns.map((c) => (
              <span key={c} className="flex-1">
                {colLabel(c)}
              </span>
            ))}
            <span className="w-8" />
          </div>
          <div className="grid max-h-60 gap-2 overflow-auto">
            {rows.map((row, r) => (
              <div key={r} className="flex gap-2">
                {columns.map((c, ci) => (
                  <Input
                    key={c}
                    className="flex-1 font-mono"
                    aria-label={cellLabel(c, r)}
                    value={row[ci] ?? ""}
                    onChange={(e) => setCell(r, ci, e.target.value)}
                  />
                ))}
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="w-8"
                  aria-label={t("redis.new_key.remove_row", { row: r + 1 })}
                  disabled={rows.length === 1}
                  onClick={() => setRows((rs) => rs.filter((_, i) => i !== r))}
                >
                  <X aria-hidden />
                </Button>
              </div>
            ))}
          </div>
          <Button type="button" variant="outline" size="sm" className="justify-self-start" onClick={() => setRows((rs) => [...rs, []])}>
            {t("redis.new_key.add_row")}
          </Button>
        </div>
      )}
      <div className="grid gap-2">
        <Label htmlFor={`${id}-ttl`}>{t("redis.new_key.ttl")}</Label>
        <Input id={`${id}-ttl`} inputMode="numeric" value={ttl} onChange={(e) => setTtl(e.target.value)} />
      </div>
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {"message" in error ? error.message : errorText(error.failure)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={pending}>
          {t("redis.new_key.create")}
        </Button>
      </DialogFooter>
    </form>
  );
}
