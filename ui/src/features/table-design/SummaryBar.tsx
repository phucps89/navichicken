import { useTranslation } from "react-i18next";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import type { usePreview } from "./queries";

/** What applying the draft would do, or why it cannot be previewed. */
export function SummaryBar({ preview }: { preview: ReturnType<typeof usePreview> }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { data, error, previous, updating } = preview;
  // While updating, the last numbers stay, dimmed and labelled.
  const shown = data ?? (updating ? previous : undefined);
  const summary = shown && shown.issues.length === 0 ? shown.summary : undefined;
  return (
    <div role="status" aria-busy={updating} className="flex flex-wrap items-center gap-2 text-xs">
      {updating ? <span className="font-medium">{t("table_design.summary_updating")}</span> : null}
      {error ? <span className="text-destructive">{errorText(error)}</span> : null}
      {data && data.issues.length > 0 ? (
        <span className="text-destructive">{t("errors.ddl.validation_failed", { count: data.issues.length })}</span>
      ) : null}
      {summary ? (
        <span className={cn(updating && "opacity-50")}>
          {[
            t("table_design.summary", { count: summary.statements }),
            t("table_design.summary_rewrite", { count: summary.rewrite + summary.locking }),
            t("table_design.summary_data_loss", { count: summary.data_loss }),
            ...(summary.requires_lock > 0 ? [t("table_design.summary_lock", { count: summary.requires_lock })] : []),
          ].join(" · ")}
        </span>
      ) : null}
    </div>
  );
}
