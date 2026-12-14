import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, type ReactNode, useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import {
  commands,
  type ConnectionView_Serialize,
  type IpcBytes,
  type KvItem,
  type KvOp_Deserialize,
  type ValuePage_Serialize,
  type ValueRequest_Deserialize,
} from "@/ipc/bindings";
import { call, IpcErrorException, useErrorText } from "@/ipc/client";
import { codeInputProps } from "@/lib/codeInput";
import { type BytesMode, bytesId, displayHead, displayToBytes, editableLength, readBytes, sameBytes, toEditable, toEditableMultiline, toEscaped } from "../bytes";
import { escapeErrorText, useApplyOp } from "../NewKeyDialog";
import { redisKeys } from "../queries";

/** What every value viewer shows: the value of `redisKey` (the scan's own bytes) in database `db`. */
export type ViewerProps = { connection: ConnectionView_Serialize; db: number; redisKey: IpcBytes };

/** Items read per window of a hash, set, list or sorted set. */
export const PAGE = 100;

/** One window of the value (`redis_read_value`). */
export function readValue(p: ViewerProps, req: ValueRequest_Deserialize): Promise<ValuePage_Serialize> {
  return call(commands.redisReadValue(p.connection.config.id, p.db, p.redisKey, req));
}

/** The query key of one window: under [`redisKeys.value`], so an edit reads every window again. */
export function valueKey(p: ViewerProps, ...window: unknown[]) {
  return [...redisKeys.value(p.connection.config.id, p.db, p.redisKey), ...window];
}

/** How many bytes `b` holds. */
export function byteLength(b: IpcBytes): number {
  if (b.t === "utf8") return new TextEncoder().encode(b.v).length;
  return (b.v.length / 4) * 3 - (b.v.endsWith("==") ? 2 : b.v.endsWith("=") ? 1 : 0);
}

/**
 * Most editor text a value may take to be edited: 4 MiB (UTF-16 units),
 * counting escapes for a value edited escaped. A longer value is shown
 * read-only (its first [`HEAD_SHOWN`] as text, all of it in hex).
 */
export const EDIT_MAX = 4 * 1024 * 1024;
/** How much of a value too large to edit the Text and JSON views show: 64 KiB. */
export const HEAD_SHOWN = 64 * 1024;

/** What [`isPreview`] and [`isTooLargeToEdit`] found, by item (items are kept by the query cache). */
const measured = new WeakMap<KvItem, { preview: boolean; tooLarge?: boolean }>();

function measure(item: KvItem) {
  let m = measured.get(item);
  if (!m) {
    m = { preview: byteLength(item.bytes) < item.len };
    measured.set(item, m);
  }
  return m;
}

/** Whether the item is cut to a preview (`bytes` holds less than `len`): its bytes cannot name or replace it. */
export function isPreview(item: KvItem): boolean {
  return measure(item).preview;
}

/** Whether the item's editor text (multi-line, escaped when needed) is over [`EDIT_MAX`]. */
export function isTooLargeToEdit(item: KvItem): boolean {
  const m = measure(item);
  m.tooLarge ??= editableLength(item.bytes, true, EDIT_MAX) > EDIT_MAX;
  return m.tooLarge;
}

/** The bytes the draft's text stands for, read again only when the text or its mode changes. */
export function useRead(draft: Draft) {
  return useMemo(() => readBytes(draft.text, draft.mode), [draft.text, draft.mode]);
}

/** The `code` of an IPC error, if it is one. */
export function errorCode(e: unknown): string | null {
  const err = e instanceof IpcErrorException ? e.error : e;
  return err && typeof err === "object" && typeof (err as { code?: unknown }).code === "string" ? (err as { code: string }).code : null;
}

/**
 * Edits of the viewed value. `submit` applies an op behind the safety gate
 * (`redis_apply`; the backend decides whether to confirm or block): `true`
 * once it ran, then the value's windows and the key info are read again;
 * `false` when the user cancelled or it was blocked; a failure throws.
 * `run` does the same for an action outside a dialog and keeps its failure.
 */
export function useValueEdits(p: ViewerProps) {
  const apply = useApplyOp(p.connection, p.db);
  const client = useQueryClient();
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<unknown>(null);

  const submit = async (op: KvOp_Deserialize): Promise<boolean> => {
    if ((await apply(op)) === null) return false;
    const connId = p.connection.config.id;
    await Promise.all([
      client.invalidateQueries({ queryKey: redisKeys.value(connId, p.db, p.redisKey) }),
      client.invalidateQueries({ queryKey: redisKeys.keyInfo(connId, p.db, p.redisKey) }),
    ]);
    return true;
  };

  const run = async (op: KvOp_Deserialize): Promise<boolean> => {
    if (pending) return false;
    setFailure(null);
    setPending(true);
    try {
      return await submit(op);
    } catch (e) {
      setFailure(e);
      return false;
    } finally {
      setPending(false);
    }
  };

  return { submit, run, pending, failure, setFailure };
}

/** An error, as an alert. */
export function Failure({ error, children }: { error: unknown; children?: ReactNode }) {
  const errorText = useErrorText();
  return (
    <div role="alert" className="flex items-center gap-2 text-sm text-destructive">
      <span className="min-w-0 flex-1">{errorText(error)}</span>
      {children}
    </div>
  );
}

/** Longest part of an item written on screen, in characters. */
const MAX_SHOWN = 1000;

/**
 * The text an item is shown as: the bytes rule ([`bytesToDisplay`]) on its
 * head, cut past [`MAX_SHOWN`] characters with `…`. Only the head is
 * escaped: a value loaded in full may be 64 MiB.
 */
export function itemShownText(item: KvItem): string {
  const { text, cut } = displayHead(item.bytes, MAX_SHOWN);
  return cut || text.length > MAX_SHOWN ? `${Array.from(text).slice(0, MAX_SHOWN).join("")}…` : text;
}

/**
 * An item (field, member, element, value) shown by the bytes rule
 * ([`bytesToDisplay`]: hidden characters or a leading quote → escaped in
 * quotes), cut on screen past [`MAX_SHOWN`] characters, and marked when it
 * is a preview.
 */
export function ItemText({ item }: { item: KvItem }) {
  const { t } = useTranslation();
  const shown = itemShownText(item);
  return (
    <span className="font-mono break-all whitespace-pre-wrap">
      {shown}
      {isPreview(item) ? <span className="ml-1 font-sans text-xs text-muted-foreground">{t("redis.value.item_preview", { total: item.len })}</span> : null}
    </span>
  );
}

/** Text being edited and how it becomes bytes. */
export type Draft = { mode: BytesMode; text: string };

/**
 * How existing bytes are put in a field to edit: escaped whenever the field
 * could drop or change a byte (an `<input>` strips newlines; a
 * `<textarea>` turns `\r\n` into `\n`). A new item starts empty, as text.
 */
export function draftOf(b: IpcBytes | null, multiline: boolean): Draft {
  if (!b) return { mode: "text", text: "" };
  return multiline ? toEditableMultiline(b) : toEditable(b);
}

/**
 * A field for bytes: the text, and how it is read (text or escapes).
 * Switching the mode rewrites the text to the same bytes in the other
 * form; bytes the field cannot show as text stay escaped.
 */
export function BytesField({
  label,
  draft,
  read,
  onChange,
  multiline = false,
  readOnly = false,
  autoFocus,
}: {
  label: string;
  draft: Draft;
  /** The draft's bytes ([`useRead`]), read once by the owner of the draft. */
  read: ReturnType<typeof readBytes>;
  onChange: (draft: Draft) => void;
  multiline?: boolean;
  readOnly?: boolean;
  autoFocus?: boolean;
}) {
  const { t } = useTranslation();
  const id = useId();
  const [refused, setRefused] = useState(false);

  const changeMode = (mode: BytesMode) => {
    setRefused(false);
    // Unreadable text has no bytes to keep: it is read the other way.
    if (!read.bytes) return onChange({ mode, text: draft.text });
    if (mode === "escaped") return onChange({ mode, text: toEscaped(read.bytes) });
    const next = draftOf(read.bytes, multiline);
    if (next.mode === "text") onChange(next);
    else setRefused(true);
  };

  const common = {
    id: `${id}-text`,
    className: "font-mono",
    value: draft.text,
    readOnly,
    autoFocus,
    "aria-invalid": read.error ? true : undefined,
    "aria-describedby": read.error ? `${id}-error` : undefined,
    ...codeInputProps,
  };
  return (
    <div className="grid gap-2">
      <div className="flex items-center gap-2">
        <Label htmlFor={`${id}-text`} className="flex-1">
          {label}
        </Label>
        <NativeSelect
          className="w-40"
          aria-label={t("redis.value.mode_of", { field: label })}
          value={draft.mode}
          disabled={readOnly}
          onChange={(e) => changeMode(e.target.value as BytesMode)}
        >
          <option value="text">{t("redis.bytes.text")}</option>
          <option value="escaped">{t("redis.bytes.escaped")}</option>
        </NativeSelect>
      </div>
      {multiline ? (
        <Textarea {...common} rows={8} onChange={(e) => onChange({ ...draft, text: e.target.value })} />
      ) : (
        <Input {...common} onChange={(e) => onChange({ ...draft, text: e.target.value })} />
      )}
      {draft.mode === "escaped" && !readOnly ? <p className="text-xs text-muted-foreground">{t("redis.bytes.escaped_help")}</p> : null}
      {read.error ? (
        <p id={`${id}-error`} className="text-xs text-destructive">
          {escapeErrorText(t, read.error)}
        </p>
      ) : null}
      {refused ? <p className="text-xs text-muted-foreground">{t("redis.value.text_refused")}</p> : null}
    </div>
  );
}

/** A dialog whose content (a form) is mounted only while it is open, so each opening starts afresh. */
export function ValueDialog({ open, onClose, title, children }: { open: boolean; onClose: () => void; title: string; children: ReactNode }) {
  return (
    <Dialog open={open} onOpenChange={(o) => (o ? undefined : onClose())}>
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
        </DialogHeader>
        {open ? children : null}
      </DialogContent>
    </Dialog>
  );
}

/**
 * The form of a [`ValueDialog`]. `submit` returns `true` when done (the
 * dialog closes), `false` to stay (the gate was cancelled), or a message
 * saying what is wrong; a thrown error is shown and the dialog stays.
 */
export function DialogForm({
  submit,
  canSubmit,
  onDone,
  children,
}: {
  submit: () => Promise<boolean | string>;
  canSubmit: boolean;
  onDone: () => void;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [problem, setProblem] = useState<{ message: string } | { failure: unknown } | null>(null);
  const [pending, setPending] = useState(false);

  const onSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!canSubmit || pending) return;
    setProblem(null);
    setPending(true);
    try {
      const outcome = await submit();
      if (outcome === true) onDone();
      else if (typeof outcome === "string") setProblem({ message: outcome });
    } catch (err) {
      setProblem({ failure: err });
    } finally {
      setPending(false);
    }
  };

  return (
    <form className="grid gap-4" onSubmit={(e) => void onSubmit(e)}>
      {children}
      {problem ? (
        <p role="alert" className="text-sm text-destructive">
          {"message" in problem ? problem.message : errorText(problem.failure)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onDone}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={!canSubmit || pending}>
          {t("redis.value.save")}
        </Button>
      </DialogFooter>
    </form>
  );
}

/**
 * A form for one item's bytes. Editing an existing item (`initial`) can
 * be saved only once the bytes differ; a new item starts empty.
 */
export function BytesForm({
  label,
  initial,
  multiline = false,
  onSubmit,
  onDone,
}: {
  label: string;
  initial: IpcBytes | null;
  multiline?: boolean;
  onSubmit: (bytes: IpcBytes) => Promise<boolean | string>;
  onDone: () => void;
}) {
  const [draft, setDraft] = useState(() => draftOf(initial, multiline));
  const read = useRead(draft);
  const changed = useMemo(() => read.bytes !== null && (initial === null || !sameBytes(read.bytes, initial)), [read, initial]);
  return (
    <DialogForm canSubmit={changed} onDone={onDone} submit={() => onSubmit(read.bytes!)}>
      <BytesField label={label} draft={draft} read={read} onChange={setDraft} multiline={multiline} autoFocus />
    </DialogForm>
  );
}

/** A small icon button for a row action; `label` names the action and its item. */
export function RowAction({ label, disabled, reason, onClick, children }: { label: string; disabled?: boolean; reason?: string; onClick: () => void; children: ReactNode }) {
  return (
    <Button type="button" variant="ghost" size="icon-sm" aria-label={label} title={disabled && reason ? reason : label} disabled={disabled} onClick={onClick}>
      {children}
    </Button>
  );
}

/**
 * `HSCAN` / `SSCAN` windows of [`PAGE`] items matching `pattern` (none:
 * every item); `fetchNextPage` reads the next one.
 */
export function useScanPages(p: ViewerProps, type: "hash" | "set", pattern: IpcBytes | null) {
  return useInfiniteQuery({
    queryKey: valueKey(p, type, pattern && bytesId(pattern)),
    queryFn: ({ pageParam }) => readValue(p, { t: type, v: { cursor: pageParam, count: PAGE, pattern } }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => (last.t === "hash" || last.t === "set" ? (last.v.cursor ?? undefined) : undefined),
  });
}

/** The `MATCH` pattern of a scan (a glob, typed as text); empty reads every item. */
export function PatternFilter({ label, onApply }: { label: string; onApply: (pattern: IpcBytes | null) => void }) {
  const { t } = useTranslation();
  const id = useId();
  const [text, setText] = useState("");
  const apply = (e: FormEvent) => {
    e.preventDefault();
    onApply(text === "" ? null : displayToBytes(text, "text"));
  };
  return (
    <form className="flex items-center gap-2" onSubmit={apply}>
      <Label htmlFor={id} className="sr-only">
        {label}
      </Label>
      <Input id={id} className="h-8 w-48 font-mono" placeholder={label} value={text} onChange={(e) => setText(e.target.value)} {...codeInputProps} />
      <Button type="submit" variant="outline" size="sm">
        {t("redis.value.filter")}
      </Button>
    </form>
  );
}
