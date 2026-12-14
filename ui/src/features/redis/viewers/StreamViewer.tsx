import { useInfiniteQuery } from "@tanstack/react-query";
import { X } from "lucide-react";
import { useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type { IpcBytes, StreamEntry } from "@/ipc/bindings";
import { codeInputProps } from "@/lib/codeInput";
import { type BytesMode, readBytes } from "../bytes";
import { BytesModeSelect, escapeErrorText } from "../NewKeyDialog";
import { DialogForm, Failure, ItemText, readValue, useValueEdits, ValueDialog, valueKey, type ViewerProps } from "./shared";

/** Entries read per page. */
const STREAM_PAGE = 50;
/** An entry id as `XADD` takes it: `ms`, `ms-seq` or `ms-*`. */
const ENTRY_ID = /^\d+(-(\d+|\*))?$/;

/**
 * A stream, newest entries first, in pages of 50 (`XREVRANGE`) with "Load
 * older". Entries are added (`StreamAdd`, id `*` or explicit) and the
 * selected ones deleted (`StreamDel`). Consumer groups are shown read-only.
 */
export function StreamViewer(props: ViewerProps) {
  const { t } = useTranslation();
  const query = useInfiniteQuery({
    queryKey: valueKey(props, "stream"),
    queryFn: ({ pageParam }) => readValue(props, { t: "stream", v: { from: pageParam, count: STREAM_PAGE, rev: true } }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => (last.t === "stream" ? (last.v.next ?? undefined) : undefined),
  });
  const edits = useValueEdits(props);
  const [adding, setAdding] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());

  const pages = useMemo(() => (query.data?.pages ?? []).flatMap((p) => (p.t === "stream" ? [p.v] : [])), [query.data]);
  const entries = useMemo(() => {
    // An entry added meanwhile can shift a page boundary: show each id once.
    const ids = new Set<string>();
    const out: StreamEntry[] = [];
    for (const page of pages) {
      for (const e of page.entries) {
        if (!ids.has(e.id)) out.push(e);
        ids.add(e.id);
      }
    }
    return out;
  }, [pages]);
  const total = pages.at(-1)?.total;
  const groups = pages[0]?.groups ?? [];
  const chosen = entries.filter((e) => selected.has(e.id)).map((e) => e.id);

  const toggle = (id: string, on: boolean) =>
    setSelected((s) => {
      const next = new Set(s);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
  const deleteSelected = async () => {
    if (await edits.run({ t: "stream_del", v: { key: props.redisKey, ids: chosen } })) setSelected(new Set());
  };

  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className="flex-1 text-xs text-muted-foreground">{total === undefined ? null : t("redis.value.stream.total", { total })}</span>
        <Button type="button" variant="outline" size="sm" disabled={chosen.length === 0 || edits.pending} onClick={() => void deleteSelected()}>
          {t("redis.value.stream.delete_selected")}
        </Button>
        <Button type="button" variant="outline" size="sm" onClick={() => setAdding(true)}>
          {t("redis.value.stream.add")}
        </Button>
      </div>
      {query.isError ? <Failure error={query.error} /> : null}
      {edits.failure ? <Failure error={edits.failure} /> : null}

      <table aria-label={t("redis.value.stream.table")} className="w-full table-fixed text-sm">
        <thead className="text-left text-muted-foreground">
          <tr>
            <th className="w-8" />
            <th className="w-48 font-medium">{t("redis.value.stream.id_header")}</th>
            <th className="font-medium">{t("redis.value.stream.fields")}</th>
          </tr>
        </thead>
        <tbody>
          {entries.map((entry) => (
            <tr key={entry.id} className="border-t align-top">
              <td className="py-1">
                <input
                  type="checkbox"
                  aria-label={t("redis.value.stream.select", { id: entry.id })}
                  checked={selected.has(entry.id)}
                  onChange={(e) => toggle(entry.id, e.target.checked)}
                />
              </td>
              <td className="py-1 pr-2 font-mono">{entry.id}</td>
              <td className="py-1">
                <dl className="grid grid-cols-[minmax(0,1fr)_minmax(0,2fr)] gap-x-3">
                  {entry.fields.map(([field, value], i) => (
                    <div key={i} className="contents">
                      <dt className="text-muted-foreground">
                        <ItemText item={field} />
                      </dt>
                      <dd>
                        <ItemText item={value} />
                      </dd>
                    </div>
                  ))}
                </dl>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {query.hasNextPage ? (
        <Button type="button" variant="outline" size="sm" className="justify-self-start" disabled={query.isFetching} onClick={() => void query.fetchNextPage()}>
          {t("redis.value.stream.older")}
        </Button>
      ) : null}

      <table aria-label={t("redis.value.stream.groups")} className="w-full text-sm">
        <caption className="text-left text-sm font-medium">{t("redis.value.stream.groups")}</caption>
        <thead className="text-left text-muted-foreground">
          <tr>
            <th className="font-medium">{t("redis.value.stream.group")}</th>
            <th className="font-medium">{t("redis.value.stream.consumers")}</th>
            <th className="font-medium">{t("redis.value.stream.pending")}</th>
            <th className="font-medium">{t("redis.value.stream.last_delivered")}</th>
          </tr>
        </thead>
        <tbody>
          {groups.map((g) => (
            <tr key={g.name} className="border-t">
              <td className="py-1">{g.name}</td>
              <td className="py-1">{g.consumers}</td>
              <td className="py-1">{g.pending}</td>
              <td className="py-1 font-mono">{g.last_delivered_id}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {groups.length === 0 && pages.length > 0 ? <p className="text-xs text-muted-foreground">{t("redis.value.stream.no_groups")}</p> : null}

      <ValueDialog open={adding} onClose={() => setAdding(false)} title={t("redis.value.stream.add_title")}>
        <AddEntryForm
          onDone={() => setAdding(false)}
          onSubmit={(id, fields) => edits.submit({ t: "stream_add", v: { key: props.redisKey, id, fields } })}
        />
      </ValueDialog>
    </div>
  );
}

/** A new entry: its id (`*` lets the server pick) and field / value rows, read in one input mode. */
function AddEntryForm({ onSubmit, onDone }: { onSubmit: (id: string | null, fields: [IpcBytes, IpcBytes][]) => Promise<boolean>; onDone: () => void }) {
  const { t } = useTranslation();
  const id = useId();
  const [entryId, setEntryId] = useState("*");
  const [mode, setMode] = useState<BytesMode>("text");
  const [rows, setRows] = useState<[string, string][]>([["", ""]]);
  const columns = [t("redis.value.stream.field"), t("redis.value.value")];
  const cellLabel = (c: number, r: number) => t("redis.value.stream.cell", { column: columns[c], row: r + 1 });

  const submit = async (): Promise<boolean | string> => {
    const typed = entryId.trim();
    if (typed !== "*" && typed !== "" && !ENTRY_ID.test(typed)) return t("redis.value.stream.id_invalid");
    const fields: [IpcBytes, IpcBytes][] = [];
    for (const [r, row] of rows.entries()) {
      const pair: IpcBytes[] = [];
      for (const [c, text] of row.entries()) {
        const read = readBytes(text, mode);
        if (!read.bytes) return t("redis.value.cell_error", { field: cellLabel(c, r), message: escapeErrorText(t, read.error) });
        pair.push(read.bytes);
      }
      fields.push([pair[0]!, pair[1]!]);
    }
    return onSubmit(typed === "*" || typed === "" ? null : typed, fields);
  };
  const setCell = (r: number, c: number, text: string) => setRows((rs) => rs.map((row, i) => (i === r ? (c === 0 ? [text, row[1]] : [row[0], text]) : row)));

  return (
    <DialogForm canSubmit={rows.length > 0} onDone={onDone} submit={submit}>
      <div className="grid grid-cols-2 gap-3">
        <div className="grid gap-2">
          <Label htmlFor={`${id}-id`}>{t("redis.value.stream.id")}</Label>
          <Input id={`${id}-id`} className="font-mono" value={entryId} onChange={(e) => setEntryId(e.target.value)} {...codeInputProps} />
        </div>
        <div className="grid gap-2">
          <Label htmlFor={`${id}-mode`}>{t("redis.bytes.mode")}</Label>
          <BytesModeSelect id={`${id}-mode`} value={mode} onChange={setMode} />
        </div>
      </div>
      {mode === "escaped" ? <p className="text-xs text-muted-foreground">{t("redis.bytes.escaped_help")}</p> : null}
      <div className="grid max-h-60 gap-2 overflow-auto">
        {rows.map((row, r) => (
          <div key={r} className="flex gap-2">
            {row.map((text, c) => (
              <Input
                key={c}
                className="flex-1 font-mono"
                aria-label={cellLabel(c, r)}
                value={text}
                onChange={(e) => setCell(r, c, e.target.value)}
                {...codeInputProps}
              />
            ))}
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="w-8"
              aria-label={t("redis.value.stream.remove_row", { row: r + 1 })}
              disabled={rows.length === 1}
              onClick={() => setRows((rs) => rs.filter((_, i) => i !== r))}
            >
              <X aria-hidden />
            </Button>
          </div>
        ))}
      </div>
      <Button type="button" variant="outline" size="sm" className="justify-self-start" onClick={() => setRows((rs) => [...rs, ["", ""]])}>
        {t("redis.value.stream.add_row")}
      </Button>
    </DialogForm>
  );
}
