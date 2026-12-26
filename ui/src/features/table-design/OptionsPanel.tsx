import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useSessions } from "@/features/connections/sessionStore";
import { commands, type CharsetChoice_Serialize as CharsetChoice, type TableOptions_Serialize as TableOptions } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { ConvertCharsetDialog } from "./ConvertCharsetDialog";
import { setOptions } from "./designModel";
import type { PanelProps } from "./panelParts";
import type { usePreview } from "./queries";

const ENGINES = ["InnoDB", "MyISAM", "MEMORY", "ARCHIVE"];

type Props = Pick<PanelProps, "design" | "locked" | "onEdit" | "id"> & {
  connId: string;
  /** The tab is the one shown, with a usable connection. */
  enabled: boolean;
  preview: ReturnType<typeof usePreview>;
  onConvert: (choice: CharsetChoice | null) => void;
};

export function OptionsPanel({ design, locked, onEdit, id, connId, enabled, preview, onConvert }: Props) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [converting, setConverting] = useState(false);
  const { draft, original, capabilities } = design;
  const options = draft.options;
  const was = original?.options;
  const mysql = capabilities.mysql_table_options;
  const generation = useSessions((s) => s.open[connId]?.generation);
  const database = useQuery({
    queryKey: ["table_design", "database_options", connId, generation],
    queryFn: () => call(commands.databaseOptions(connId)),
    enabled: enabled && mysql,
  });
  const charsets = database.data?.kind === "my_sql" ? database.data.charsets : [];
  // A conversion also sets the table's defaults, over whatever the draft says.
  const converted = design.convertCharset;
  const shownCharset = converted?.charset ?? options.charset;
  const charset = charsets.find((c) => c.name === shownCharset);
  const shownCollation = converted ? (converted.collation ?? charset?.default_collation ?? null) : options.collation;
  const set = (value: Partial<TableOptions>) => onEdit((d) => setOptions(d, value));
  // "Default" can only be said where nothing is set yet: the server has no statement that unsets these.
  const unset = (value: string | null | undefined) =>
    value ? null : <option value="">{t("table_design.default_choice")}</option>;
  const choices = (list: (string | null | undefined)[]) =>
    [...new Set(list.filter((v): v is string => !!v))].map((v) => (
      <option key={v} value={v}>
        {v}
      </option>
    ));
  const row = (label: string, control: React.ReactNode, hint?: { id: string; text: string }) => (
    <div className="flex flex-col gap-0.5">
      <label className="flex items-center gap-2 text-xs">
        <span className="w-32 shrink-0">{label}</span>
        {control}
      </label>
      {hint ? (
        <p id={hint.id} className="text-xs text-muted-foreground">
          {hint.text}
        </p>
      ) : null}
    </div>
  );
  const hint = (name: string, key: "default_charset_hint" | "empty_keeps_current") => ({
    id: `${id}-${name}-hint`,
    text: t(`table_design.${key}`),
  });

  return (
    <div className="flex max-w-xl flex-col gap-2">
      {database.error ? <p className="text-xs text-destructive">{errorText(database.error)}</p> : null}
      {mysql ? (
        <>
          {row(
            t("table_design.options.engine"),
            <NativeSelect
              className="h-7"
              value={options.engine ?? ""}
              disabled={locked}
              aria-label={t("table_design.options.engine")}
              onChange={(e) => set({ engine: e.target.value || null })}
            >
              {unset(was?.engine)}
              {choices([...ENGINES, was?.engine, options.engine])}
            </NativeSelect>,
          )}
          {row(
            t("table_design.options.charset"),
            <NativeSelect
              className="h-7"
              value={shownCharset ?? ""}
              disabled={locked || converted !== null}
              aria-label={t("table_design.options.charset")}
              aria-describedby={converted ? `${id}-converted` : `${id}-charset-hint`}
              onChange={(e) => {
                const next = e.target.value || null;
                // Back to the original charset is back to its collation: no change left over.
                const collation =
                  next === (was?.charset ?? null) ? (was?.collation ?? null) : (charsets.find((c) => c.name === next)?.default_collation ?? null);
                set({ charset: next, collation });
              }}
            >
              {unset(was?.charset)}
              {choices([...charsets.map((c) => c.name), was?.charset, shownCharset])}
            </NativeSelect>,
            hint("charset", "default_charset_hint"),
          )}
          {row(
            t("table_design.options.collation"),
            <NativeSelect
              className="h-7"
              value={shownCollation ?? ""}
              disabled={locked || converted !== null || options.charset === null}
              aria-label={t("table_design.options.collation")}
              aria-describedby={converted ? `${id}-converted` : undefined}
              onChange={(e) => set({ collation: e.target.value || null })}
            >
              {unset(was?.collation)}
              {choices([...(charset?.collations ?? []), shownCollation])}
            </NativeSelect>,
          )}
          {converted ? (
            <p id={`${id}-converted`} className="text-xs text-muted-foreground">
              {t("table_design.convert.sets_default")}
            </p>
          ) : null}
        </>
      ) : null}
      {row(
        t("table_design.col.comment"),
        <Textarea
          rows={2}
          value={options.comment ?? ""}
          disabled={locked}
          aria-label={t("table_design.col.comment")}
          onChange={(e) => set({ comment: e.target.value || null })}
        />,
      )}
      {mysql
        ? row(
            t("table_design.options.auto_increment"),
            <Input
              type="number"
              min={1}
              className="h-7"
              value={options.auto_increment ?? ""}
              disabled={locked}
              aria-label={t("table_design.options.auto_increment")}
              aria-describedby={`${id}-auto-increment-hint`}
              onChange={(e) => {
                const next = Number(e.target.value);
                set({ auto_increment: Number.isSafeInteger(next) && next > 0 ? next : null });
              }}
            />,
            hint("auto-increment", "empty_keeps_current"),
          )
        : null}
      {capabilities.tablespace
        ? row(
            t("table_design.options.tablespace"),
            <Input
              className="h-7"
              value={options.tablespace ?? ""}
              disabled={locked}
              aria-label={t("table_design.options.tablespace")}
              aria-describedby={`${id}-tablespace-hint`}
              onChange={(e) => set({ tablespace: e.target.value || null })}
            />,
            hint("tablespace", "empty_keeps_current"),
          )
        : null}
      {options.partition !== null ? (
        <div className="text-xs">
          <p>{t("table_design.options.partition")}</p>
          <pre className="whitespace-pre-wrap rounded border bg-muted/40 p-2">{options.partition}</pre>
        </div>
      ) : null}
      {/* A new table has no data to convert. */}
      {mysql && !design.isNew ? (
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <Button type="button" size="xs" variant="outline" disabled={locked} onClick={() => setConverting(true)}>
            {t("table_design.convert.open")}
          </Button>
          {design.convertCharset ? (
            <>
              <span className="font-medium">
                {t("table_design.convert.pending", {
                  charset: [design.convertCharset.charset, design.convertCharset.collation].filter(Boolean).join(" / "),
                })}
              </span>
              <Button type="button" size="xs" variant="ghost" disabled={locked} onClick={() => onConvert(null)}>
                {t("table_design.convert.clear")}
              </Button>
            </>
          ) : null}
        </div>
      ) : null}
      {/* The dialog is a portal: it must not outlive the tab being shown. */}
      {converting && enabled ? (
        <ConvertCharsetDialog
          design={design}
          charsets={charsets}
          initial={design.convertCharset?.charset ?? options.charset ?? (database.data?.kind === "my_sql" ? database.data.default_charset : "")}
          locked={locked}
          preview={preview}
          onConvert={onConvert}
          onClose={() => setConverting(false)}
        />
      ) : null}
    </div>
  );
}
