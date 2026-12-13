import { Check, Loader2, Lock, Plus, Undo2 } from "lucide-react";
import { useReducer, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { GridEditing } from "@/features/grid/ResultGrid";
import type { TableRef_Serialize } from "@/ipc/bindings";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { useErrorText } from "@/ipc/client";
import { shortcutLabel } from "@/lib/shortcuts";
import { ApplyEditsDialog, type ApplyProgress, type ApplyRequest } from "./ApplyEditsDialog";
import type { IpcValue } from "@/ipc/bindings";
import { EMPTY_EDITS, type EditAction, editReducer, type PendingEdits, pendingCount, rowKeyValues, toRowEdits } from "./editState";

/** How rows of the result map to the table. */
export interface RowEditContext {
  /** The table's key columns (source names). */
  keyColumns: string[];
  /** Each result column's name in the table (`null`: unknown, never written). */
  sourceColumns: (string | null)[];
  /** The row as the grid received it now. */
  original: (index: number) => IpcValue[] | undefined;
}

/**
 * Pending grid edits of one result and the way to apply them, shared by
 * the table data tab and editor results over one table (`editable_table`).
 * `target` is `null` while the result cannot be edited (`only`: the rows
 * were read with Postgres `FROM ONLY`).
 *
 * A change to an existing row records the row's key (its original key
 * values) when it is made, so later reloads cannot redirect it.
 *
 * `kept`: for an owner that outlives the view (its view can be unmounted
 * while an apply runs): pending edits to start from (`state` is the current
 * ones, to keep), whether an apply is still running (`applying`: no second
 * apply, and no editing unless this view's dialog runs it) and how the last
 * one failed, fed by `onProgress`. `onApplied` and `onProgress` are called
 * even when the apply ends after the view was unmounted.
 */
export function useGridEdits(
  target: { connId: string; table: TableRef_Serialize; only: boolean } | null,
  ctx: RowEditContext,
  onApplied: (statements: number) => void,
  kept: {
    initial?: PendingEdits;
    applying?: boolean;
    applyError?: unknown;
    onProgress?: (progress: ApplyProgress) => void;
  } = {},
) {
  const { t } = useTranslation();
  const [state, rawDispatch] = useReducer(editReducer, kept.initial ?? EMPTY_EDITS);
  const applying = kept.applying ?? false;
  const dispatch = (action: EditAction) => {
    if ((action.type === "edit" || action.type === "deleteRow") && action.row.kind === "existing" && !action.key) {
      const key = rowKeyValues(ctx.keyColumns, ctx.sourceColumns, ctx.original(action.row.index));
      if (key) rawDispatch({ ...action, key });
      return;
    }
    rawDispatch(action);
  };
  const [request, setRequest] = useState<ApplyRequest | null>(null);
  const [error, setError] = useState<unknown>(null);
  /** The discard-all shortcut asks first (pending count when asked). */
  const [confirmDiscard, setConfirmDiscard] = useState<number | null>(null);
  const next = useRef(0);

  const start = () => {
    if (!target || applying) return;
    try {
      const edits = toRowEdits(state, ctx.sourceColumns);
      next.current += 1;
      setError(null);
      setRequest({ id: next.current, connId: target.connId, table: target.table, only: target.only, edits });
    } catch (e) {
      setError(e);
    }
  };

  // An apply started by an earlier mount of the view still runs: read-only until it ends.
  const editing: GridEditing | null = target && !(applying && request === null) ? { state, dispatch } : null;
  const pending = pendingCount(state);
  const dialog = (
    <>
      <ConfirmDialog
        open={confirmDiscard !== null}
        title={t("edit.discard_confirm_title")}
        description={t("edit.discard_confirm_description", { count: confirmDiscard ?? 0 })}
        confirmLabel={t("edit.discard")}
        pending={false}
        error={null}
        onConfirm={() => {
          setConfirmDiscard(null);
          rawDispatch({ type: "clear" });
        }}
        onOpenChange={(open) => (open ? undefined : setConfirmDiscard(null))}
      />
      <ApplyEditsDialog
      request={request}
      onProgress={kept.onProgress}
      onClose={() => setRequest(null)}
      onApplied={(n) => {
        setRequest(null);
        dispatch({ type: "clear" });
        onApplied(n);
      }}
    />
    </>
  );
  return {
    state,
    editing,
    pending,
    start,
    discard: () => dispatch({ type: "clear" }),
    /** Discard all, after a confirmation when there is anything to drop. */
    requestDiscard: () => {
      if (pending > 0) setConfirmDiscard(pending);
    },
    addRow: () => dispatch({ type: "insertRow" }),
    applying,
    error: error ?? kept.applyError ?? null,
    dialog,
  };
}

/** Add row / discard / apply, or why the grid is read-only. */
export function EditBar({
  edits,
  readOnlyReason,
  notice,
  addRowShortcut = false,
}: {
  edits: ReturnType<typeof useGridEdits>;
  /** An error code saying why editing is off, or `null` when editable. */
  readOnlyReason: string | null;
  /** A message after the last apply. */
  notice?: string | null;
  /** ⌘/Ctrl+I adds a row here (the table data tab). */
  addRowShortcut?: boolean;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  if (!edits.editing) {
    if (edits.applying && !readOnlyReason) {
      return (
        <p role="status" className="flex items-center gap-1 border-b bg-muted/50 px-2 py-1 text-xs text-muted-foreground">
          <Loader2 className="size-3 animate-spin" aria-hidden />
          {t("edit.applying")}
        </p>
      );
    }
    if (readOnlyReason) {
      return (
        <p role="note" className="flex items-center gap-1 border-b bg-muted/50 px-2 py-1 text-xs text-muted-foreground">
          <Lock className="size-3" aria-hidden />
          {t("edit.read_only", {
            reason: t(`edit.why.${readOnlyReason.replaceAll(".", "_")}`, {
              defaultValue: errorText({ code: readOnlyReason, params: {}, detail: null }),
            }),
          })}
        </p>
      );
    }
    // Editing ended by the last apply (an editor result): say so and why.
    return notice ? (
      <p role="status" className="flex items-center gap-1 border-b bg-muted/50 px-2 py-1 text-xs text-muted-foreground">
        <Lock className="size-3" aria-hidden />
        {notice}
      </p>
    ) : null;
  }
  return (
    <div className="flex flex-wrap items-center gap-1 border-b px-2 py-1 text-xs">
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="h-6 px-2 text-xs"
        title={addRowShortcut ? t("shortcuts.hint", { label: t("edit.add_row"), keys: shortcutLabel("grid.add_row") }) : undefined}
        onClick={edits.addRow}
      >
        <Plus className="size-3" aria-hidden />
        {t("edit.add_row")}
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="h-6 px-2 text-xs"
        disabled={edits.pending === 0}
        title={t("shortcuts.hint", { label: t("edit.discard"), keys: shortcutLabel("grid.discard") })}
        onClick={edits.discard}
      >
        <Undo2 className="size-3" aria-hidden />
        {t("edit.discard")}
      </Button>
      <Button
        type="button"
        size="sm"
        className="h-6 px-2 text-xs"
        disabled={edits.pending === 0 || edits.applying}
        title={t("shortcuts.hint", { label: t("edit.apply_title"), keys: shortcutLabel("grid.apply") })}
        onClick={edits.start}
      >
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
