import { Pencil, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { IpcBytes, KvItem } from "@/ipc/bindings";
import { bytesId, bytesToDisplay } from "../bytes";
import { BytesForm, Failure, isPreview, ItemText, PatternFilter, RowAction, useScanPages, useValueEdits, ValueDialog, type ViewerProps } from "./shared";

type Dialog = { kind: "add" } | { kind: "edit"; member: KvItem };

/**
 * A set in `SSCAN` windows of 100 with a member pattern and "Load more".
 * Members are added (`SetAdd`), changed (`SetReplace`, naming the old
 * member by the bytes the scan returned) and deleted (`SetRem`). A member
 * cut to a preview is read-only.
 */
export function SetViewer(props: ViewerProps) {
  const { t } = useTranslation();
  const [pattern, setPattern] = useState<IpcBytes | null>(null);
  const query = useScanPages(props, "set", pattern);
  const edits = useValueEdits(props);
  const [dialog, setDialog] = useState<Dialog | null>(null);

  const members = useMemo(() => {
    // A later SSCAN window may repeat a member: keep its first appearance.
    const ids = new Set<string>();
    const out: [string, KvItem][] = [];
    for (const page of query.data?.pages ?? []) {
      if (page.t !== "set") continue;
      for (const member of page.v.members) {
        const id = bytesId(member.bytes);
        if (!ids.has(id)) out.push([id, member]);
        ids.add(id);
      }
    }
    return out;
  }, [query.data]);

  const close = () => setDialog(null);
  const key = props.redisKey;
  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <PatternFilter label={t("redis.value.set.filter")} onApply={setPattern} />
        <span className="flex-1" />
        <Button type="button" variant="outline" size="sm" onClick={() => setDialog({ kind: "add" })}>
          {t("redis.value.set.add")}
        </Button>
      </div>
      {query.isError ? <Failure error={query.error} /> : null}
      {edits.failure ? <Failure error={edits.failure} /> : null}

      <table aria-label={t("redis.value.set.table")} className="w-full table-fixed text-sm">
        <thead className="text-left text-muted-foreground">
          <tr>
            <th className="font-medium">{t("redis.value.set.member")}</th>
            <th className="w-20" />
          </tr>
        </thead>
        <tbody>
          {members.map(([id, member]) => {
            const name = bytesToDisplay(member.bytes);
            const cut = isPreview(member);
            return (
              <tr key={id} className="border-t align-top">
                <td className="py-1 pr-2">
                  <ItemText item={member} />
                </td>
                <td className="py-1 text-right whitespace-nowrap">
                  <RowAction
                    label={t("redis.value.edit_item", { name })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => setDialog({ kind: "edit", member })}
                  >
                    <Pencil />
                  </RowAction>
                  <RowAction
                    label={t("redis.value.delete_item", { name })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => void edits.run({ t: "set_rem", v: { key, members: [member.bytes] } })}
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

      <ValueDialog open={dialog !== null} onClose={close} title={dialog?.kind === "edit" ? t("redis.value.set.edit_title") : t("redis.value.set.add_title")}>
        {dialog?.kind === "edit" ? (
          <BytesForm
            label={t("redis.value.set.member")}
            initial={dialog.member.bytes}
            onDone={close}
            onSubmit={(member) => edits.submit({ t: "set_replace", v: { key, old: dialog.member.bytes, new: member } })}
          />
        ) : (
          <BytesForm label={t("redis.value.set.member")} initial={null} onDone={close} onSubmit={(member) => edits.submit({ t: "set_add", v: { key, members: [member] } })} />
        )}
      </ValueDialog>
    </div>
  );
}
