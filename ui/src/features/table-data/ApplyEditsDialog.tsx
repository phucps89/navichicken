import { useQuery } from "@tanstack/react-query";
import { AlertTriangle, Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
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
 * Applying grid edits: first the SQL that will run (`preview_edits`), then
 * `apply_edits`. When the safety gate asks (Prod), the statements are listed
 * for confirmation and applied again with the single-use token; a blocked
 * edit (read-only connection) or a failure (rolled back) is shown here.
 */
export function ApplyEditsDialog({
  request,
  onApplied,
  onClose,
}: {
  request: ApplyRequest | null;
  onApplied: (statements: number) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={request !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent className="max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t("edit.apply_title")}</DialogTitle>
          <DialogDescription>{t("edit.apply_description")}</DialogDescription>
        </DialogHeader>
        {request ? <ApplyFlow key={request.id} request={request} onApplied={onApplied} onClose={onClose} /> : null}
      </DialogContent>
    </Dialog>
  );
}

type Phase =
  | { kind: "preview" }
  | { kind: "applying" }
  | { kind: "confirm"; token: string; items: ConfirmItem_Serialize[] }
  | { kind: "error"; error: unknown };

function ApplyFlow({ request, onApplied, onClose }: { request: ApplyRequest; onApplied: (n: number) => void; onClose: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [phase, setPhase] = useState<Phase>({ kind: "preview" });
  const [typed, setTyped] = useState("");
  const preview = useQuery({
    queryKey: ["preview-edits", request.id],
    queryFn: () => call(commands.previewEdits(request.connId, request.table, request.edits, request.only)),
    gcTime: 0,
    staleTime: Infinity,
    retry: false,
  });

  const apply = async (token: string | null) => {
    setPhase({ kind: "applying" });
    try {
      const outcome = await call(commands.applyEdits(request.connId, request.table, request.edits, request.only, token));
      switch (outcome.kind) {
        case "applied":
          onApplied(outcome.statements);
          break;
        case "needs_confirmation":
          setTyped("");
          setPhase({ kind: "confirm", token: outcome.token, items: outcome.items });
          break;
        case "blocked":
          setPhase({ kind: "error", error: { code: outcome.code, params: {}, detail: null } });
          break;
      }
    } catch (error) {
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

  if (phase.kind === "confirm") {
    const names = phase.items.flatMap((i) => (i.type_name ? [i.type_name] : []));
    const ready = names.length === 0 || names.every((n) => n === typed);
    return (
      <>
        <p role="alert" className="flex items-center gap-2 text-sm font-medium text-red-600">
          <AlertTriangle className="size-4" aria-hidden />
          {t("edit.confirm_needed")}
        </p>
        <ul className="grid max-h-80 gap-1 overflow-auto">
          {phase.items.map((item) => (
            <li key={item.statement_index} className="rounded border border-red-600/40 px-2 py-1">
              <span className="text-xs text-muted-foreground">
                {t("results.confirm_item", {
                  n: item.statement_index + 1,
                  reason:
                    item.reason.kind === "prod_write" ? t("results.confirm_reason.prod_write") : t("results.confirm_reason.dangerous"),
                })}
              </span>
              <pre className="font-mono text-xs break-all whitespace-pre-wrap">{item.sql_preview}</pre>
            </li>
          ))}
        </ul>
        {names.length > 0 ? (
          <label className="grid gap-1 text-sm">
            {t("edit.type_name", { name: names[0] })}
            <Input value={typed} onChange={(e) => setTyped(e.target.value)} />
          </label>
        ) : null}
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button type="button" variant="destructive" disabled={!ready} onClick={() => void apply(phase.token)}>
            {t("edit.confirm_apply")}
          </Button>
        </DialogFooter>
      </>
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
        <Button type="button" disabled={phase.kind === "applying"} onClick={() => void apply(null)}>
          {phase.kind === "applying" ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          {t("edit.apply", { count: preview.data.length })}
        </Button>
      </DialogFooter>
    </>
  );
}
