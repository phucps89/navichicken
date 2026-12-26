import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { MergeConflict } from "@/ipc/bindings";

/**
 * What a reload could not carry over as it was, one row per conflict. A
 * changed field offers "Use mine" (the value from before the merge); a swap
 * that may have run is decided for the whole swap: keep it pending, or drop it.
 */
export function ConflictsPanel({
  conflicts,
  onUseMine,
  onDismiss,
  onKeepPending,
  onDropSwap,
}: {
  conflicts: MergeConflict[];
  onUseMine: (c: MergeConflict) => void;
  onDismiss: (c: MergeConflict) => void;
  onKeepPending: () => void;
  onDropSwap: () => void;
}) {
  const { t } = useTranslation();
  if (conflicts.length === 0) return null;
  const text = (c: MergeConflict) => {
    switch (c.reason.kind) {
      case "removed_on_server":
        return t("table_design.conflict.removed_on_server", { name: c.name });
      case "changed_on_server":
        return t("table_design.conflict.changed_on_server", {
          name: c.name,
          field: c.reason.field,
          value: c.reason.draft_value || t("table_design.conflict.empty_value"),
        });
      case "name_taken_on_server":
        return t("table_design.conflict.name_taken", { name: c.name });
      case "swap_may_have_run":
        return t("table_design.conflict.swap_may_have_run", { name: c.name });
    }
  };
  const swap = conflicts.some((c) => c.reason.kind === "swap_may_have_run");
  return (
    <div className="grid gap-1 rounded border border-amber-500 p-2 text-xs">
      <ul aria-label={t("table_design.conflicts")} className="grid gap-1">
        {conflicts.map((c, i) => (
          <li key={i} className="flex flex-wrap items-center gap-2">
            <span className="flex-1">{text(c)}</span>
            {c.reason.kind === "changed_on_server" ? (
              <Button type="button" size="sm" variant="outline" onClick={() => onUseMine(c)}>
                {t("table_design.conflict.use_mine")}
              </Button>
            ) : null}
            {c.reason.kind !== "swap_may_have_run" ? (
              <Button type="button" size="sm" variant="ghost" onClick={() => onDismiss(c)}>
                {t("table_design.conflict.dismiss")}
              </Button>
            ) : null}
          </li>
        ))}
      </ul>
      {swap ? (
        <div className="flex gap-2">
          <Button type="button" size="sm" variant="outline" onClick={onKeepPending}>
            {t("table_design.conflict.keep_pending")}
          </Button>
          <Button type="button" size="sm" variant="outline" onClick={onDropSwap}>
            {t("table_design.conflict.drop_swap")}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
