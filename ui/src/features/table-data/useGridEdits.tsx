import { Check, Lock, Plus, Undo2 } from "lucide-react";
import { useReducer, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { GridEditing } from "@/features/grid/ResultGrid";
import type { TableRef_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { ApplyEditsDialog, type ApplyRequest } from "./ApplyEditsDialog";
import { EMPTY_EDITS, editReducer, pendingCount, type RowEditContext, toRowEdits } from "./editState";

/**
 * Pending grid edits of one result and the way to apply them, shared by
 * the table data tab and editor results over one table (`editable_table`).
 * `target` is `null` while the result cannot be edited.
 */
export function useGridEdits(
  target: { connId: string; table: TableRef_Serialize } | null,
  ctx: RowEditContext,
  onApplied: (statements: number) => void,
) {
  const [state, dispatch] = useReducer(editReducer, EMPTY_EDITS);
  const [request, setRequest] = useState<ApplyRequest | null>(null);
  const [error, setError] = useState<unknown>(null);
  const next = useRef(0);

  const start = () => {
    if (!target) return;
    try {
      const edits = toRowEdits(state, ctx);
      next.current += 1;
      setError(null);
      setRequest({ id: next.current, connId: target.connId, table: target.table, edits });
    } catch (e) {
      setError(e);
    }
  };

  const editing: GridEditing | null = target ? { state, dispatch } : null;
  const dialog = (
    <ApplyEditsDialog
      request={request}
      onClose={() => setRequest(null)}
      onApplied={(n) => {
        setRequest(null);
        dispatch({ type: "clear" });
        onApplied(n);
      }}
    />
  );
  return {
    editing,
    pending: pendingCount(state),
    start,
    discard: () => dispatch({ type: "clear" }),
    addRow: () => dispatch({ type: "insertRow" }),
    error,
    dialog,
  };
}

/** Add row / discard / apply, or why the grid is read-only. */
export function EditBar({
  edits,
  readOnlyReason,
  notice,
}: {
  edits: ReturnType<typeof useGridEdits>;
  /** An error code saying why editing is off, or `null` when editable. */
  readOnlyReason: string | null;
  /** A message after the last apply. */
  notice?: string | null;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  if (!edits.editing) {
    return readOnlyReason ? (
      <p role="note" className="flex items-center gap-1 border-b bg-muted/50 px-2 py-1 text-xs text-muted-foreground">
        <Lock className="size-3" aria-hidden />
        {t("edit.read_only", {
          reason: t(`edit.why.${readOnlyReason.replaceAll(".", "_")}`, {
            defaultValue: errorText({ code: readOnlyReason, params: {}, detail: null }),
          }),
        })}
      </p>
    ) : null;
  }
  return (
    <div className="flex flex-wrap items-center gap-1 border-b px-2 py-1 text-xs">
      <Button type="button" variant="ghost" size="sm" className="h-6 px-2 text-xs" onClick={edits.addRow}>
        <Plus className="size-3" aria-hidden />
        {t("edit.add_row")}
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="h-6 px-2 text-xs"
        disabled={edits.pending === 0}
        onClick={edits.discard}
      >
        <Undo2 className="size-3" aria-hidden />
        {t("edit.discard")}
      </Button>
      <Button type="button" size="sm" className="h-6 px-2 text-xs" disabled={edits.pending === 0} onClick={edits.start}>
        <Check className="size-3" aria-hidden />
        {t("edit.apply_n", { count: edits.pending })}
      </Button>
      {edits.error ? (
        <span role="alert" className="text-destructive">
          {errorText(edits.error)}
        </span>
      ) : notice ? (
        <span role="status" className="text-muted-foreground">
          {notice}
        </span>
      ) : null}
      {edits.dialog}
    </div>
  );
}
