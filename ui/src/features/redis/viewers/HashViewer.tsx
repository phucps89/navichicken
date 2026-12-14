import { Pencil, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { IpcBytes, KvItem } from "@/ipc/bindings";
import { bytesId, bytesToDisplay } from "../bytes";
import {
  BytesField,
  BytesForm,
  DialogForm,
  draftOf,
  Failure,
  isPreview,
  isTooLargeToEdit,
  ItemText,
  PatternFilter,
  readValue,
  RowAction,
  useRead,
  useScanPages,
  useValueEdits,
  ValueDialog,
  type ViewerProps,
} from "./shared";

type Dialog = { kind: "add" } | { kind: "edit"; field: KvItem; value: KvItem };

/**
 * A hash in `HSCAN` windows of 100 with a field pattern and "Load more".
 * Fields are added and values edited with `HashSet`, fields deleted with
 * `HashDel`, each naming the field by the bytes the scan returned. A value
 * cut to a preview is read-only until "Load full" (`HashField { full }`),
 * and stays read-only over 4 MiB of editor text ([`EDIT_MAX`]); a field
 * cut to a preview is read-only.
 */
export function HashViewer(props: ViewerProps) {
  const { t } = useTranslation();
  const [pattern, setPattern] = useState<IpcBytes | null>(null);
  const query = useScanPages(props, "hash", pattern);
  const edits = useValueEdits(props);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  /** Values read in full, by field. */
  const [fulls, setFulls] = useState<Map<string, KvItem>>(() => new Map());
  const [seen, setSeen] = useState(query.data);
  // Windows read again: values loaded earlier may be stale.
  if (seen !== query.data) {
    setSeen(query.data);
    setFulls(new Map());
  }

  const entries = useMemo(() => {
    // A later HSCAN window may repeat a field: keep its first appearance.
    const ids = new Set<string>();
    const out: [string, KvItem, KvItem][] = [];
    for (const page of query.data?.pages ?? []) {
      if (page.t !== "hash") continue;
      for (const [field, value] of page.v.entries) {
        const id = bytesId(field.bytes);
        if (!ids.has(id)) out.push([id, field, value]);
        ids.add(id);
      }
    }
    return out;
  }, [query.data]);

  const loadFull = async (id: string, field: KvItem) => {
    edits.setFailure(null);
    try {
      const page = await readValue(props, { t: "hash_field", v: { field: field.bytes, full: true } });
      if (page.t === "field") setFulls((m) => new Map(m).set(id, page.v.value));
    } catch (e) {
      edits.setFailure(e);
    }
  };

  const close = () => setDialog(null);
  const key = props.redisKey;
  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <PatternFilter label={t("redis.value.hash.filter")} onApply={setPattern} />
        <span className="flex-1" />
        <Button type="button" variant="outline" size="sm" onClick={() => setDialog({ kind: "add" })}>
          {t("redis.value.hash.add")}
        </Button>
      </div>
      {query.isError ? <Failure error={query.error} /> : null}
      {edits.failure ? <Failure error={edits.failure} /> : null}

      <table aria-label={t("redis.value.hash.table")} className="w-full table-fixed text-sm">
        <thead className="text-left text-muted-foreground">
          <tr>
            <th className="w-2/5 font-medium">{t("redis.value.hash.field")}</th>
            <th className="font-medium">{t("redis.value.value")}</th>
            <th className="w-20" />
          </tr>
        </thead>
        <tbody>
          {entries.map(([id, field, stored]) => {
            const value = fulls.get(id) ?? stored;
            const name = bytesToDisplay(field.bytes);
            const fieldCut = isPreview(field);
            const valueCut = isPreview(value);
            const tooLarge = !valueCut && isTooLargeToEdit(value);
            return (
              <tr key={id} className="border-t align-top">
                <td className="py-1 pr-2">
                  <ItemText item={field} />
                </td>
                <td className="py-1 pr-2">
                  <ItemText item={value} />
                  {tooLarge ? <span className="ml-2 text-xs text-muted-foreground">{t("redis.value.too_long")}</span> : null}
                  {valueCut && !fieldCut ? (
                    fulls.has(id) ? (
                      <span className="ml-2 text-xs text-muted-foreground">{t("redis.value.too_long")}</span>
                    ) : (
                      <Button
                        type="button"
                        variant="link"
                        size="xs"
                        aria-label={t("redis.value.load_full_item", { name })}
                        onClick={() => void loadFull(id, field)}
                      >
                        {t("redis.value.load_full")}
                      </Button>
                    )
                  ) : null}
                </td>
                <td className="py-1 text-right whitespace-nowrap">
                  <RowAction
                    label={t("redis.value.edit_item", { name })}
                    disabled={fieldCut || valueCut || tooLarge || edits.pending}
                    reason={t(tooLarge ? "redis.value.too_long" : "redis.value.cut_readonly")}
                    onClick={() => setDialog({ kind: "edit", field, value })}
                  >
                    <Pencil />
                  </RowAction>
                  <RowAction
                    label={t("redis.value.delete_item", { name })}
                    disabled={fieldCut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => void edits.run({ t: "hash_del", v: { key, fields: [field.bytes] } })}
                  >
                    <Trash2 />
                  </RowAction>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {query.hasNextPage ? (
        <Button type="button" variant="outline" size="sm" className="justify-self-start" disabled={query.isFetching} onClick={() => void query.fetchNextPage()}>
          {t("redis.value.load_more")}
        </Button>
      ) : null}

      <ValueDialog
        open={dialog !== null}
        onClose={close}
        title={dialog?.kind === "edit" ? t("redis.value.hash.edit_title", { name: bytesToDisplay(dialog.field.bytes) }) : t("redis.value.hash.add_title")}
      >
        {dialog?.kind === "edit" ? (
          <BytesForm
            label={t("redis.value.value")}
            initial={dialog.value.bytes}
            multiline
            onDone={close}
            onSubmit={(value) => edits.submit({ t: "hash_set", v: { key, field: dialog.field.bytes, value } })}
          />
        ) : (
          <AddFieldForm onDone={close} onSubmit={(field, value) => edits.submit({ t: "hash_set", v: { key, field, value } })} />
        )}
      </ValueDialog>
    </div>
  );
}

function AddFieldForm({ onSubmit, onDone }: { onSubmit: (field: IpcBytes, value: IpcBytes) => Promise<boolean>; onDone: () => void }) {
  const { t } = useTranslation();
  const [field, setField] = useState(() => draftOf(null, false));
  const [value, setValue] = useState(() => draftOf(null, true));
  const f = useRead(field);
  const v = useRead(value);
  return (
    <DialogForm canSubmit={f.bytes !== null && v.bytes !== null} onDone={onDone} submit={() => onSubmit(f.bytes!, v.bytes!)}>
      <BytesField label={t("redis.value.hash.field")} draft={field} read={f} onChange={setField} autoFocus />
      <BytesField label={t("redis.value.value")} draft={value} read={v} onChange={setValue} multiline />
    </DialogForm>
  );
}
