import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Pencil, TextCursorInput, Trash2 } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import type { IpcBytes, ZItem } from "@/ipc/bindings";
import { codeInputProps } from "@/lib/codeInput";
import { bytesId, bytesToDisplay, readBytes } from "../bytes";
import { SCORE } from "../NewKeyDialog";
import {
  BytesField,
  BytesForm,
  DialogForm,
  draftOf,
  Failure,
  isPreview,
  ItemText,
  PAGE,
  readValue,
  RowAction,
  useValueEdits,
  ValueDialog,
  valueKey,
  type ViewerProps,
} from "./shared";

type Dialog = { kind: "add" } | { kind: "score"; item: ZItem } | { kind: "rename"; item: ZItem };

/**
 * A sorted set in rank windows of 100 (`ZRANGE` / `ZREVRANGE`), ascending
 * or descending. Scores stay the strings Redis returns and are typed as
 * strings (numbers, exponents, `inf`, `-inf`), never parsed into a JS
 * number. Members are added and scores edited with `ZAdd`, renamed with
 * `ZReplace` (keeping the score as read) and removed with `ZRem`, each
 * naming the member by the bytes Redis returned. A member cut to a preview
 * is read-only.
 */
export function ZSetViewer(props: ViewerProps) {
  const { t } = useTranslation();
  const id = useId();
  const [start, setStart] = useState(0);
  const [rev, setRev] = useState(false);
  const query = useQuery({
    queryKey: valueKey(props, "zset", start, rev),
    queryFn: () => readValue(props, { t: "zset", v: { start, count: PAGE, rev } }),
    placeholderData: keepPreviousData,
  });
  const edits = useValueEdits(props);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const page = query.data?.t === "zset" ? query.data.v : null;

  const close = () => setDialog(null);
  const key = props.redisKey;
  const title = (d: Dialog | null) => {
    if (d?.kind === "score") return t("redis.value.zset.edit_score", { name: bytesToDisplay(d.item.member.bytes) });
    if (d?.kind === "rename") return t("redis.value.zset.rename", { name: bytesToDisplay(d.item.member.bytes) });
    return t("redis.value.zset.add_title");
  };
  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <Label htmlFor={`${id}-order`} className="sr-only">
          {t("redis.value.zset.order")}
        </Label>
        <NativeSelect
          id={`${id}-order`}
          className="h-8 w-48"
          value={rev ? "desc" : "asc"}
          onChange={(e) => {
            setRev(e.target.value === "desc");
            setStart(0);
          }}
        >
          <option value="asc">{t("redis.value.zset.asc")}</option>
          <option value="desc">{t("redis.value.zset.desc")}</option>
        </NativeSelect>
        <span className="flex-1" />
        <Button type="button" variant="outline" size="sm" onClick={() => setDialog({ kind: "add" })}>
          {t("redis.value.zset.add")}
        </Button>
      </div>
      {query.isError ? <Failure error={query.error} /> : null}
      {edits.failure ? <Failure error={edits.failure} /> : null}

      <table aria-label={t("redis.value.zset.table")} className="w-full table-fixed text-sm">
        <thead className="text-left text-muted-foreground">
          <tr>
            <th className="w-20 font-medium">{t("redis.value.zset.rank")}</th>
            <th className="font-medium">{t("redis.value.zset.member")}</th>
            <th className="w-48 font-medium">{t("redis.value.zset.score")}</th>
            <th className="w-28" />
          </tr>
        </thead>
        <tbody>
          {page?.items.map((item, i) => {
            const name = bytesToDisplay(item.member.bytes);
            const cut = isPreview(item.member);
            return (
              <tr key={bytesId(item.member.bytes)} className="border-t align-top">
                <td className="py-1 pr-2 font-mono text-muted-foreground">{page.start + i}</td>
                <td className="py-1 pr-2">
                  <ItemText item={item.member} />
                </td>
                <td className="py-1 pr-2 font-mono break-all">{item.score}</td>
                <td className="py-1 text-right whitespace-nowrap">
                  <RowAction
                    label={t("redis.value.zset.edit_score", { name })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => setDialog({ kind: "score", item })}
                  >
                    <Pencil />
                  </RowAction>
                  <RowAction
                    label={t("redis.value.zset.rename", { name })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => setDialog({ kind: "rename", item })}
                  >
                    <TextCursorInput />
                  </RowAction>
                  <RowAction
                    label={t("redis.value.delete_item", { name })}
                    disabled={cut || edits.pending}
                    reason={t("redis.value.cut_readonly")}
                    onClick={() => void edits.run({ t: "zrem", v: { key, members: [item.member.bytes] } })}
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

      <ValueDialog open={dialog !== null} onClose={close} title={title(dialog)}>
        {dialog?.kind === "score" ? (
          <ScoreForm
            initial={dialog.item.score}
            onDone={close}
            onSubmit={(_, score) => edits.submit({ t: "zadd", v: { key, member: dialog.item.member.bytes, score } })}
          />
        ) : dialog?.kind === "rename" ? (
          <BytesForm
            label={t("redis.value.zset.member")}
            initial={dialog.item.member.bytes}
            onDone={close}
            onSubmit={(member) => edits.submit({ t: "zreplace", v: { key, old: dialog.item.member.bytes, new: member, score: dialog.item.score } })}
          />
        ) : dialog ? (
          <ScoreForm withMember initial="" onDone={close} onSubmit={(member, score) => edits.submit({ t: "zadd", v: { key, member: member!, score } })} />
        ) : null}
      </ValueDialog>
    </div>
  );
}

/**
 * A score as typed (and, `withMember`, a new member). The score is sent
 * as the trimmed text; an existing score can be saved once it differs.
 */
function ScoreForm({
  initial,
  withMember = false,
  onSubmit,
  onDone,
}: {
  initial: string;
  withMember?: boolean;
  onSubmit: (member: IpcBytes | null, score: string) => Promise<boolean>;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const id = useId();
  const [member, setMember] = useState(() => draftOf(null, false));
  const [score, setScore] = useState(initial);
  const m = readBytes(member.text, member.mode);
  const s = score.trim();
  const valid = SCORE.test(s);
  const canSubmit = valid && (withMember ? m.bytes !== null : s !== initial);
  return (
    <DialogForm canSubmit={canSubmit} onDone={onDone} submit={() => onSubmit(withMember ? m.bytes : null, s)}>
      {withMember ? <BytesField label={t("redis.value.zset.member")} draft={member} onChange={setMember} autoFocus /> : null}
      <div className="grid gap-2">
        <Label htmlFor={`${id}-score`}>{t("redis.value.zset.score")}</Label>
        <Input
          id={`${id}-score`}
          className="font-mono"
          value={score}
          onChange={(e) => setScore(e.target.value)}
          autoFocus={!withMember}
          aria-invalid={s !== "" && !valid ? true : undefined}
          aria-describedby={s !== "" && !valid ? `${id}-error` : undefined}
          {...codeInputProps}
        />
        {s !== "" && !valid ? (
          <p id={`${id}-error`} className="text-xs text-destructive">
            {t("redis.value.zset.score_invalid")}
          </p>
        ) : null}
      </div>
    </DialogForm>
  );
}
