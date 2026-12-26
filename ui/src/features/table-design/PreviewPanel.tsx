import { useTranslation } from "react-i18next";
import { openQueryTab } from "@/app/tabActions";
import { Button } from "@/components/ui/button";
import { DdlLabels } from "@/features/safety/ConfirmDialog";
import type { DdlStatement_Serialize } from "@/ipc/bindings";
import type { Refused } from "./useApplyDesign";

/** The online clauses a "Run with lock" rendering leaves out. */
const ONLINE_CLAUSE = /,\s*(ALGORITHM|LOCK)\s*=\s*\w+/gi;

/** Where the statement the server refused to run online is: by its SQL, else by its place. */
function refusedAt(statements: DdlStatement_Serialize[], refused: Refused | null): number {
  if (!refused) return -1;
  const bare = (sql: string) => sql.replace(ONLINE_CLAUSE, "").trim();
  const at = statements.findIndex((s) => bare(s.sql) === bare(refused.sql));
  return at >= 0 ? at : refused.index;
}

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
  const lockedAt = refusedAt(statements, refused);
  return (
    <div className="grid gap-2 p-1">
      {statements.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t("errors.ddl.no_changes")}</p>
      ) : (
        <ol aria-label={t("table_design.statements")} className="grid gap-2">
          {statements.map((s, i) => {
            const locked = i === lockedAt;
            return (
              <li key={i} aria-label={t("table_design.statement_n", { n: i + 1 })} className="rounded border px-2 py-1">
                <pre className="font-mono text-xs break-all whitespace-pre-wrap">{s.sql}</pre>
                {s.requires_lock ? <p className="text-xs font-medium text-amber-700">{t("table_design.needs_lock")}</p> : null}
                <DdlLabels
                  ddl={s}
                  impact={locked ? "locking" : s.impact}
                  note={locked ? t("table_design.algorithm_refused") : undefined}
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
