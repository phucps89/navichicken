import { useQuery } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useConnections } from "@/features/connections/queries";
import { ConfirmDialog } from "@/features/safety/ConfirmDialog";
import { commands, type ConfirmItem_Serialize, type RowEditInput, type TableRef_Serialize } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";

/** Edits the user asked to apply; `id` is new for every request. */
export interface ApplyRequest {
  id: number;
  connId: string;
  table: TableRef_Serialize;
  edits: RowEditInput[];
  /** The rows were read with Postgres `FROM ONLY`. */
  only: boolean;
}

/**
 * Where an apply stands, for an owner that outlives the dialog: `applying`
 * while `apply_edits` runs, then `failed` (nothing applied, rolled back or
 * blocked) or `idle` (the safety gate asks to confirm first). Success is
 * `onApplied`.
 */
export type ApplyProgress = { kind: "applying" } | { kind: "failed"; error: unknown } | { kind: "idle" };

/**
 * Applying grid edits: first the SQL that will run (`preview_edits`), then
 * `apply_edits`. When the safety gate asks (Prod, dangerous statements), the
 * confirm dialog opens over this one: confirming applies the same edits again
 * with the single-use token, cancelling drops the token and goes back to the
 * preview. A blocked edit (read-only connection) or a failure (rolled back)
 * is shown here.
 */
export function ApplyEditsDialog({
  request,
  onApplied,
  onClose,
  onProgress,
}: {
  request: ApplyRequest | null;
  /** Also called when the dialog was closed (or unmounted) while applying. */
  onApplied: (statements: number) => void;
  onClose: () => void;
  /** Also called when the dialog was closed (or unmounted) while applying. */
  onProgress?: (progress: ApplyProgress) => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={request !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent className="max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t("edit.apply_title")}</DialogTitle>
          <DialogDescription>{t("edit.apply_description")}</DialogDescription>
        </DialogHeader>
        {request ? <ApplyFlow key={request.id} request={request} onApplied={onApplied} onClose={onClose} onProgress={onProgress} /> : null}
      </DialogContent>
    </Dialog>
  );
}

type Phase =
  | { kind: "preview" }
  | { kind: "applying" }
  | { kind: "confirm"; token: string; items: ConfirmItem_Serialize[] }
  | { kind: "error"; error: unknown };

function ApplyFlow({
  request,
  onApplied,
  onClose,
  onProgress,
}: {
  request: ApplyRequest;
  onApplied: (n: number) => void;
  onClose: () => void;
  onProgress?: (progress: ApplyProgress) => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [phase, setPhase] = useState<Phase>({ kind: "preview" });
  const connection = useConnections().data?.find((c) => c.config.id === request.connId);
  const preview = useQuery({
    queryKey: ["preview-edits", request.id],
    queryFn: () => call(commands.previewEdits(request.connId, request.table, request.edits, request.only)),
    gcTime: 0,
    staleTime: Infinity,
    retry: false,
  });

  const apply = async (token: string | null) => {
    setPhase({ kind: "applying" });
    onProgress?.({ kind: "applying" });
    try {
      const outcome = await call(commands.applyEdits(request.connId, request.table, request.edits, request.only, token));
      switch (outcome.kind) {
        case "applied":
          onApplied(outcome.statements);
          break;
        case "needs_confirmation":
          onProgress?.({ kind: "idle" });
          setPhase({ kind: "confirm", token: outcome.token, items: outcome.items });
          break;
        case "blocked": {
          const error = { code: outcome.code, params: {}, detail: null };
          onProgress?.({ kind: "failed", error });
          setPhase({ kind: "error", error });
          break;
        }
      }
    } catch (error) {
      onProgress?.({ kind: "failed", error });
      setPhase({ kind: "error", error });
    }
  };

  if (preview.error) {
    return (
      <>
        <p role="alert" className="text-sm text-destructive">
          {errorText(preview.error)}
        </p>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
        </DialogFooter>
      </>
    );
  }
  if (!preview.data) {
    return (
      <p className="flex items-center gap-2 text-sm text-muted-foreground">
        <Loader2 className="size-4 animate-spin" aria-hidden />
        {t("edit.preparing")}
      </p>
    );
  }

  return (
    <>
      <ol className="grid max-h-96 list-decimal gap-1 overflow-auto pl-6">
        {preview.data.map((sql, i) => (
          <li key={i} className="font-mono text-xs break-all whitespace-pre-wrap">
            {sql}
          </li>
        ))}
      </ol>
      {phase.kind === "error" ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(phase.error)}
        </p>
      ) : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onClose}>
          {t("common.cancel")}
        </Button>
        <Button type="button" disabled={phase.kind !== "preview" && phase.kind !== "error"} onClick={() => void apply(null)}>
          {phase.kind === "applying" ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          {t("edit.apply", { count: preview.data.length })}
        </Button>
      </DialogFooter>
      {phase.kind === "confirm" ? (
        <ConfirmDialog
          key={phase.token}
          // The connection list is loaded before a table opens; if it is gone, err on the side of Prod.
          connection={{
            name: connection?.config.name ?? request.connId,
            environment: connection?.config.environment ?? "Prod",
          }}
          items={phase.items}
          onConfirm={() => void apply(phase.token)}
          onCancel={() => setPhase({ kind: "preview" })}
        />
      ) : null}
    </>
  );
}
