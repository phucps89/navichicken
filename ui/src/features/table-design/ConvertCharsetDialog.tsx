import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { NativeSelect } from "@/components/ui/native-select";
import type { CharsetChoice_Serialize as CharsetChoice, CharsetInfo } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import type { TableDesignState } from "./designTabState";
import type { usePreview } from "./queries";

/** Sets `convertCharset` (rewrites the stored text), never the table's default charset. */
export function ConvertCharsetDialog({
  design,
  charsets,
  initial,
  locked,
  preview,
  onConvert,
  onClose,
}: {
  design: TableDesignState;
  charsets: CharsetInfo[];
  initial: string;
  locked: boolean;
  preview: ReturnType<typeof usePreview>;
  onConvert: (choice: CharsetChoice | null) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const chosen = design.convertCharset;
  const [picked, setPicked] = useState<string | null>(null);
  const options = design.draft.options;
  const [pickedCollation, setCollation] = useState<string | null>(null);
  // `database_options` may answer after the dialog opened.
  const charset = picked ?? initial;
  // Until one is picked: the conversion's, else the draft's default of this charset.
  const collation =
    pickedCollation ?? (chosen ? (chosen.collation ?? "") : options.charset === charset ? (options.collation ?? "") : "");
  const was = design.original?.options;
  const defaultOverridden =
    was !== undefined &&
    (was.charset !== options.charset || was.collation !== options.collation) &&
    (options.charset !== charset || (options.collation ?? "") !== collation);
  // The preview describes the conversion that is set, not one still being picked.
  const current = chosen !== null && chosen.charset === charset && (chosen.collation ?? "") === collation;
  const info = charsets.find((c) => c.name === charset);

  // CONVERT TO resets these, whatever the draft says about them.
  const overridden = design.draft.columns
    .filter((c) => {
      const was = design.original?.columns.find((o) => o.id === c.id);
      return was && (was.charset !== c.charset || was.collation !== c.collation);
    })
    .map((c) => c.name);
  const statement = preview.data?.statements.find((s) => s.explain_key.startsWith("mysql_convert_charset"));
  const columns = statement?.params.columns;

  return (
    <Dialog open onOpenChange={(open) => (open ? null : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("table_design.convert.title")}</DialogTitle>
          <DialogDescription>{t("table_design.convert.description")}</DialogDescription>
        </DialogHeader>
        <label className="flex items-center gap-2 text-xs">
          <span className="w-24 shrink-0">{t("table_design.convert.charset")}</span>
          <NativeSelect
            className="h-7"
            value={charset}
            disabled={locked}
            aria-label={t("table_design.convert.charset")}
            onChange={(e) => {
              setPicked(e.target.value);
              setCollation("");
            }}
          >
            {charsets.map((c) => (
              <option key={c.name} value={c.name}>
                {c.name}
              </option>
            ))}
          </NativeSelect>
        </label>
        <label className="flex items-center gap-2 text-xs">
          <span className="w-24 shrink-0">{t("table_design.convert.collation")}</span>
          <NativeSelect
            className="h-7"
            value={collation}
            disabled={locked}
            aria-label={t("table_design.convert.collation")}
            onChange={(e) => setCollation(e.target.value)}
          >
            <option value="">{t("table_design.default_choice")}</option>
            {info?.collations.map((c) => (
              <option key={c} value={c}>
                {c}
              </option>
            ))}
          </NativeSelect>
        </label>
        {overridden.length > 0 ? (
          <p role="alert" className="text-xs text-destructive">
            {t("table_design.convert.overrides", { columns: overridden.join(", ") })}
          </p>
        ) : null}
        {defaultOverridden ? (
          <p role="alert" className="text-xs text-destructive">
            {t("table_design.convert.overrides_default")}
          </p>
        ) : null}
        {current ? (
          <div role="status" className="text-xs">
            {preview.updating ? <p>{t("table_design.summary_updating")}</p> : null}
            {preview.error ? <p className="text-destructive">{errorText(preview.error)}</p> : null}
            {preview.data && preview.data.issues.length > 0 ? (
              <p className="text-destructive">{t("errors.ddl.validation_failed", { count: preview.data.issues.length })}</p>
            ) : null}
            {statement ? (
              <p>{columns ? t("table_design.convert.columns", { columns }) : t("table_design.convert.no_own_columns")}</p>
            ) : null}
          </div>
        ) : null}
        <DialogFooter>
          <Button type="button" size="sm" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
          {chosen ? (
            <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => onConvert(null)}>
              {t("table_design.convert.clear")}
            </Button>
          ) : null}
          <Button
            type="button"
            size="sm"
            disabled={locked || !info}
            onClick={() => onConvert({ charset, collation: collation || null })}
          >
            {t("table_design.convert.apply")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
