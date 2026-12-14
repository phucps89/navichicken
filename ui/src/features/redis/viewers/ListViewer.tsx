import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Pencil, Trash2 } from "lucide-react";
import { type FormEvent, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type { KvItem, KvOp_Deserialize } from "@/ipc/bindings";
import { BytesForm, errorCode, Failure, isPreview, ItemText, PAGE, readValue, RowAction, useValueEdits, ValueDialog, valueKey, type ViewerProps } from "./shared";

type Dialog = { kind: "push"; head: boolean } | { kind: "edit"; index: number; item: KvItem };

/** The backend refused an edit: the element at the index is no longer the one shown. */
const LIST_CHANGED = "redis.list_changed";

/**
 * A list in windows of 100 elements (`LRANGE`), with previous / next and
 * jump to index. An element is edited (`ListSet`) or removed
 * (`ListRemoveAt`) by its index with the bytes shown as `expected`, so the
 * edit is refused (`redis.list_changed`) if the list moved meanwhile: the
 * viewer then asks to reload, and never retries by itself. An element cut
 * to a preview is read-only. Elements are pushed at the head or the tail.
 */
export function ListViewer(props: ViewerProps) {
  const { t } = useTranslation();
  const id = useId();
  const [start, setStart] = useState(0);
  const [jump, setJump] = useState("");
  const query = useQuery({
    queryKey: valueKey(props, "list", start),
    queryFn: () => readValue(props, { t: "list", v: { start, count: PAGE } }),
    placeholderData: keepPreviousData,
  });
  const edits = useValueEdits(props);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const page = query.data?.t === "list" ? query.data.v : null;

  /** `edits.submit`, except that a changed list closes the dialog and asks to reload. */
  const submit = async (op: KvOp_Deserialize) => {
    try {
      return await edits.submit(op);
    } catch (e) {
      if (errorCode(e) !== LIST_CHANGED) throw e;
      edits.setFailure(e);
      return true;
    }
  };
  const reload = () => {
    edits.setFailure(null);
    void query.refetch();
  };
  const jumpTo = (e: FormEvent) => {
    e.preventDefault();
    if (/^-?\d+$/.test(jump.trim())) setStart(Number(jump.trim()));
  };

  const close = () => setDialog(null);
  const key = props.redisKey;
  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <form className="flex items-center gap-2" onSubmit={jumpTo}>
          <Label htmlFor={`${id}-jump`} className="sr-only">
            {t("redis.value.list.jump")}
          </Label>
          <Input
            id={`${id}-jump`}
            className="h-8 w-32"
            inputMode="numeric"
            placeholder={t("redis.value.list.jump")}
            value={jump}
            onChange={(e) => setJump(e.target.value)}
          />
          <Button type="submit" variant="outline" size="sm" disabled={!/^-?\d+$/.test(jump.trim())}>
            {t("redis.value.list.go")}
          </Button>
        </form>
        <span className="flex-1" />
        <Button type="button" variant="outline" size="sm" onClick={() => setDialog({ kind: "push", head: true })}>
          {t("redis.value.list.push_head")}
        </Button>
        <Button type="button" variant="outline" size="sm" onClick={() => setDialog({ kind: "push", head: false })}>
          {t("redis.value.list.push_tail")}
        </Button>
      </div>
      {query.isError ? <Failure error={query.error} /> : null}
      {edits.failure ? (
        <Failure error={edits.failure}>
          {errorCode(edits.failure) === LIST_CHANGED ? (
            <Button type="button" variant="outline" size="sm" onClick={reload}>
              {t("redis.value.reload")}
            </Button>
          ) : null}
        </Failure>
      ) : null}

      <table aria-label={t("redis.value.list.table")} className="w-full table-fixed text-sm">
        <thead className="text-left text-muted-foreground">
          <tr>
            <th className="w-24 font-medium">{t("redis.value.list.index")}</th>
            <th className="font-medium">{t("redis.value.value")}</th>
            <th className="w-20" />
          </tr>
        </thead>
        <tbody>
          {page?.items.map((item, i) => {
            const index = page.start + i;
            const cut = isPreview(item);
            return (
              <tr key={index} className="border-t align-top">
                <td className="py-1 pr-2 font-mono text-muted-foreground">{index}</td>
                <td className="py-1 pr-2">
                  <ItemText item={item} />
                </td>
                <td className="py-1 text-right whitespace-nowrap">
                  <RowAction
                    label={t("redis.value.list.edit", { index })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => setDialog({ kind: "edit", index, item })}
                  >
                    <Pencil />
                  </RowAction>
                  <RowAction
                    label={t("redis.value.list.remove", { index })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => void edits.run({ t: "list_remove_at", v: { key, index, expected: item.bytes } })}
                  >
                    <Trash2 />
                  </RowAction>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {page ? (
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <span className="flex-1">
            {page.items.length > 0 ? t("redis.value.range", { from: page.start, to: page.start + page.items.length - 1, total: page.total }) : null}
          </span>
          <Button type="button" variant="outline" size="sm" disabled={page.start === 0} onClick={() => setStart(Math.max(0, page.start - PAGE))}>
            {t("redis.value.prev")}
          </Button>
          <Button type="button" variant="outline" size="sm" disabled={page.start + PAGE >= page.total} onClick={() => setStart(page.start + PAGE)}>
            {t("redis.value.next")}
          </Button>
        </div>
      ) : null}

      <ValueDialog
        open={dialog !== null}
        onClose={close}
        title={
          dialog?.kind === "edit"
            ? t("redis.value.list.edit_title", { index: dialog.index })
            : t(dialog?.head ? "redis.value.list.push_head" : "redis.value.list.push_tail")
        }
      >
        {dialog?.kind === "edit" ? (
          <BytesForm
            label={t("redis.value.value")}
            initial={dialog.item.bytes}
            multiline
            onDone={close}
            onSubmit={(value) => submit({ t: "list_set", v: { key, index: dialog.index, expected: dialog.item.bytes, value } })}
          />
        ) : dialog ? (
          <BytesForm
            label={t("redis.value.value")}
            initial={null}
            multiline
            onDone={close}
            onSubmit={(value) => submit({ t: "list_push", v: { key, values: [value], head: dialog.head } })}
          />
        ) : null}
      </ValueDialog>
    </div>
  );
}
