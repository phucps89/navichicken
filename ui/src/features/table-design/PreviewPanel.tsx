import { useTranslation } from "react-i18next";
import { openQueryTab } from "@/app/tabActions";
import { Button } from "@/components/ui/button";
import { DdlLabels } from "@/features/safety/ConfirmDialog";
import type { DdlStatement_Serialize } from "@/ipc/bindings";
import { isRefused, type Refused } from "./useApplyDesign";

/**
 * The statements applying the draft would run, in execution order, read-only,
 * each with its labels. `refused`: the statement the server would not run
 * online, shown as locking whatever the renderer predicted (Task 5 ruling).
 */
export function PreviewPanel({
  statements,
  connId,
  database,
  refused,
  canApply,
  onApply,
}: {
  statements: DdlStatement_Serialize[];
  connId: string;
  database: string | null;
  refused: Refused | null;
  canApply: boolean;
  onApply: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="grid gap-2 p-1">
      {statements.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t("errors.ddl.no_changes")}</p>
      ) : (
        <ol aria-label={t("table_design.statements")} className="grid gap-2">
          {statements.map((s, i) => {
            const locked = isRefused(s.sql, refused);
            return (
              <li key={i} aria-label={t("table_design.statement_n", { n: i + 1 })} className="rounded border px-2 py-1">
                <pre className="font-mono text-xs break-all whitespace-pre-wrap">{s.sql}</pre>
                {s.requires_lock ? <p className="text-xs font-medium text-amber-700">{t("table_design.needs_lock")}</p> : null}
                <DdlLabels
                  ddl={s}
                  impact={locked ? "locking" : s.impact}
                  note={locked ? t("ddl.refused_online") : undefined}
                />
              </li>
            );
          })}
        </ol>
      )}
      <div className="flex gap-2">
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={statements.length === 0}
          onClick={() => openQueryTab(t, connId, database, statements.map((s) => s.sql).join(";\n") + ";")}
        >
          {t("table_design.open_in_editor")}
        </Button>
        <Button type="button" size="sm" disabled={!canApply || statements.length === 0} onClick={onApply}>
          {t("table_design.apply")}
        </Button>
      </div>
    </div>
  );
}
