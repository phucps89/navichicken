import type { TFunction } from "i18next";
import { AlertTriangle } from "lucide-react";
import { AlertDialog } from "radix-ui";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, buttonVariants } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { ConfirmItem_Serialize, ConfirmReasonView, DdlItemInfo, Environment } from "@/ipc/bindings";
import { errorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { EnvBadge } from "./EnvBadge";
import { envStyles } from "./envStyles";
import { dismissGatedDialog, type GatedDialog, useGatedDialogs } from "./useGatedCall";

/** An item to confirm; `refusedOnline`: a DDL statement the server refused to run online, so it takes a lock. */
export type ConfirmItem = ConfirmItem_Serialize & { refusedOnline?: boolean };

/** The connection the statements would run on. */
export interface ConfirmConnection {
  name: string;
  environment: Environment;
}

/** Why a statement needs confirming, translated, with the object it touches. */
export function confirmReasonText(t: TFunction, reason: ConfirmReasonView): string {
  if (reason.kind === "prod_write") return t("safety.confirm.reason.prod_write");
  const danger = reason.reason;
  switch (danger.t) {
    case "drop_database":
      return t("safety.confirm.reason.drop_database", { name: danger.v.name });
    case "drop_table":
      return t("safety.confirm.reason.drop_table", { name: danger.v.name });
    case "drop_other":
      return t("safety.confirm.reason.drop_other", { kind: danger.v.kind.toUpperCase(), name: danger.v.name });
    case "truncate":
      return t("safety.confirm.reason.truncate", { name: danger.v.name });
    case "delete_without_where":
      return t("safety.confirm.reason.delete_without_where", { table: danger.v.table });
    case "update_without_where":
      return t("safety.confirm.reason.update_without_where", { table: danger.v.table });
    case "flush_db":
      return t("safety.confirm.reason.flush_db", { db: danger.v.db });
    case "flush_all":
      return t("safety.confirm.reason.flush_all", { name: danger.v.name });
    case "delete_keys":
      return t("safety.confirm.reason.delete_keys", { count: danger.v.count });
    case "delete_documents":
      return t("safety.confirm.reason.delete_documents", {
        count: danger.v.count,
        collection: danger.v.collection,
      });
    case "data_loss":
      return t("safety.confirm.reason.data_loss", { object: danger.v.object });
  }
}

/** A statement that may lose data is called out in red, in every environment. */
function isDataLoss(reason: ConfirmReasonView): boolean {
  return reason.kind === "dangerous" && reason.reason.t === "data_loss";
}

/** A DDL statement's labels: its impact, a red data-loss badge, and the explanation (or `note` instead). */
export function DdlLabels({ ddl, impact = ddl.impact, note }: { ddl: DdlItemInfo; impact?: DdlItemInfo["impact"]; note?: string }) {
  const { t } = useTranslation();
  return (
    <div className="mt-1 grid gap-1 text-xs">
      <p className="flex flex-wrap gap-1">
        <span className="rounded border px-1">{t(`ddl.impact.${impact}`)}</span>
        {ddl.data_loss ? <span className="rounded bg-red-600 px-1 text-white">{t("ddl.data_loss")}</span> : null}
      </p>
      {note ? (
        <p className="text-red-600">{note}</p>
      ) : (
        <p className="text-muted-foreground">{t(`ddl.explain.${ddl.explain_key}`, { replace: ddl.params })}</p>
      )}
    </div>
  );
}

/**
 * Asks before statements the safety gate held back run (spec §10). Shows the
 * connection and its environment, each statement (its preview, as the backend
 * gave it) with the translated reason, and a field for every name that must
 * be typed back exactly (case-sensitive) before the confirm button enables.
 * A DDL statement also shows its labels ([`DdlLabels`]); when one may lose
 * data, a red banner says so, in every environment.
 *
 * Cancel has the focus at first; Escape cancels. Enter never confirms: only a
 * click or Space on the confirm button does. `subject` names the items:
 * SQL statements, or typed Redis / MongoDB operations.
 */
export function ConfirmDialog({
  connection,
  items,
  onConfirm,
  onCancel,
  subject = "statement",
}: {
  connection: ConfirmConnection;
  items: ConfirmItem[];
  onConfirm: () => void;
  onCancel: () => void;
  subject?: "statement" | "operation";
}) {
  const { t } = useTranslation();
  const env = envStyles(connection.environment);
  // A name asked by several statements is typed once.
  const names = useMemo(() => [...new Set(items.flatMap((i) => (i.type_name ? [i.type_name] : [])))], [items]);
  const [typed, setTyped] = useState<Record<string, string>>({});
  const ready = names.every((name) => typed[name] === name);
  const dataLoss = items.some((i) => i.ddl?.data_loss);

  return (
    <AlertDialog.Root
      open
      onOpenChange={(open) => {
        if (!open) onCancel();
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-50 bg-black/50" />
        <AlertDialog.Content
          className={cn(
            "fixed top-[50%] left-[50%] z-50 grid max-h-[calc(100%-2rem)] w-full max-w-[calc(100%-2rem)] translate-x-[-50%] translate-y-[-50%] gap-4 overflow-auto rounded-lg border border-t-4 bg-background p-6 shadow-lg outline-none sm:max-w-2xl",
            env.border,
          )}
        >
          <div className="grid gap-2">
            <AlertDialog.Title className="flex items-center gap-2 text-lg leading-none font-semibold">
              <AlertTriangle className="size-5 text-red-600" aria-hidden />
              {t("safety.confirm.title")}
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground">
              {t(subject === "operation" ? "safety.confirm.description_operations" : "safety.confirm.description", {
                count: items.length,
                connection: connection.name,
              })}
            </AlertDialog.Description>
          </div>
          <p className="flex items-center gap-2 text-sm">
            <EnvBadge environment={connection.environment} />
            <span className="truncate font-medium">{connection.name}</span>
          </p>
          {dataLoss ? (
            <p role="alert" className="rounded border border-red-600 bg-red-600/10 px-2 py-1 text-sm font-medium text-red-600">
              {t("safety.confirm.data_loss_banner")}
            </p>
          ) : null}
          <ul
            aria-label={t(subject === "operation" ? "safety.confirm.operations" : "safety.confirm.statements")}
            className="grid max-h-80 gap-2 overflow-auto"
          >
            {items.map((item) => (
              <li key={item.statement_index} className={cn("rounded border border-l-4 px-2 py-1", env.border)}>
                <p className={cn("text-xs font-medium", isDataLoss(item.reason) && "text-red-600")}>
                  {t(subject === "operation" ? "safety.confirm.item_operation" : "safety.confirm.item", {
                    n: item.statement_index + 1,
                    reason: confirmReasonText(t, item.reason),
                  })}
                </p>
                <pre className="mt-1 max-h-40 overflow-auto font-mono text-xs break-all whitespace-pre-wrap">
                  {item.sql_preview}
                </pre>
                {item.ddl ? (
                  <DdlLabels
                    ddl={item.ddl}
                    impact={item.refusedOnline ? "locking" : item.ddl.impact}
                    note={item.refusedOnline ? t("ddl.refused_online") : undefined}
                  />
                ) : null}
              </li>
            ))}
          </ul>
          {names.map((name) => (
            <TypeName
              key={name}
              name={name}
              value={typed[name] ?? ""}
              onChange={(value) => setTyped((s) => ({ ...s, [name]: value }))}
            />
          ))}
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            {/* Radix focuses Cancel when the dialog opens (its ref must reach the button itself). */}
            <AlertDialog.Cancel className={buttonVariants({ variant: "outline" })}>{t("common.cancel")}</AlertDialog.Cancel>
            <Button
              type="button"
              variant="destructive"
              disabled={!ready}
              onClick={onConfirm}
              // A button clicks on Enter; this one must be pressed deliberately (click or Space).
              onKeyDown={(e) => {
                if (e.key === "Enter") e.preventDefault();
              }}
            >
              {t("safety.confirm.confirm")}
            </Button>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}

const SLOT = "\u0000";

/** "Type <name> to confirm" with the name set apart, and the field it labels. */
function TypeName({ name, value, onChange }: { name: string; value: string; onChange: (value: string) => void }) {
  const { t } = useTranslation();
  // Split around the name so it can be shown as code in any word order.
  const [before = "", after = ""] = t("safety.confirm.type_name", { name: SLOT }).split(SLOT);
  return (
    <label className="grid gap-1 text-sm">
      <span>
        {before}
        <code className="rounded bg-muted px-1 font-mono font-semibold">{name}</code>
        {after}
      </span>
      <Input
        value={value}
        onChange={(e) => onChange(e.target.value)}
        aria-invalid={value !== "" && value !== name}
        autoComplete="off"
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        className="font-mono"
      />
    </label>
  );
}

/**
 * Shows the dialogs of gated calls (`useGatedCall`), one at a time: a
 * confirmation (answered by its buttons) or why a call was blocked. Mounted
 * once, by the app shell.
 */
export function GatedCallHost() {
  const dialog = useGatedDialogs((s) => s.queue[0]);
  if (!dialog) return null;
  // Keyed by dialog: a new confirmation starts with nothing typed.
  return dialog.kind === "confirm" ? (
    <ConfirmDialog
      key={dialog.id}
      // Designer DDL are statements; Redis / MongoDB items are operations.
      subject={dialog.items.some((i) => i.ddl) ? "statement" : "operation"}
      connection={dialog.connection}
      items={dialog.items}
      onConfirm={() => dialog.answer(true)}
      onCancel={() => dialog.answer(false)}
    />
  ) : (
    <BlockedDialog key={dialog.id} dialog={dialog} />
  );
}

/** Why a gated call did not run (`errors.<code>`, as the error mapping words it). */
function BlockedDialog({ dialog }: { dialog: Extract<GatedDialog, { kind: "blocked" }> }) {
  const { t } = useTranslation();
  return (
    <AlertDialog.Root
      open
      onOpenChange={(open) => {
        if (!open) dismissGatedDialog(dialog.id);
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-50 bg-black/50" />
        <AlertDialog.Content
          className={cn(
            "fixed top-[50%] left-[50%] z-50 grid w-full max-w-[calc(100%-2rem)] translate-x-[-50%] translate-y-[-50%] gap-4 rounded-lg border border-t-4 bg-background p-6 shadow-lg outline-none sm:max-w-lg",
            envStyles(dialog.connection.environment).border,
          )}
        >
          <AlertDialog.Title className="flex items-center gap-2 text-lg leading-none font-semibold">
            <AlertTriangle className="size-5 text-red-600" aria-hidden />
            {t("safety.blocked.title")}
          </AlertDialog.Title>
          <p className="flex items-center gap-2 text-sm">
            <EnvBadge environment={dialog.connection.environment} />
            <span className="truncate font-medium">{dialog.connection.name}</span>
          </p>
          <AlertDialog.Description className="text-sm">{errorText(t, dialog.error)}</AlertDialog.Description>
          <div className="flex justify-end">
            <AlertDialog.Cancel className={buttonVariants({ variant: "outline" })}>{t("common.close")}</AlertDialog.Cancel>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
