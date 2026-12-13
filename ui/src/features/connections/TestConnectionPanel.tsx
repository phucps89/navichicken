import { AlertTriangle, Check, Loader2, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import type { TestReport_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { HostKeyMismatchDetails } from "./HostKeyDialog";

const HOST_KEY_MISMATCH = "ssh.host_key_mismatch";

/**
 * Result of Test Connection: each step that ran with ✓/✗ and its time, the
 * translated error of the step that failed, and warnings in yellow.
 */
export function TestConnectionPanel({
  report,
  pending,
  error,
}: {
  report: TestReport_Serialize | undefined;
  pending: boolean;
  /** The test could not run at all (e.g. invalid settings). */
  error: unknown;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  if (!pending && !report && !error) return null;
  const passed = report?.steps.every((s) => s.ok) ?? false;

  return (
    <section aria-label={t("connections.test.title")} className="grid gap-2 rounded-md border p-3 text-sm">
      <h3 className="font-medium">{t("connections.test.title")}</h3>
      {pending ? (
        <p role="status" className="flex items-center gap-2 text-muted-foreground">
          <Loader2 className="size-4 animate-spin" aria-hidden />
          {t("connections.test.running")}
        </p>
      ) : null}
      {!pending && error ? (
        <p role="alert" className="text-destructive">
          {errorText(error)}
        </p>
      ) : null}
      {!pending && report ? (
        <>
          <ol className="grid gap-1.5">
            {report.steps.map((s) => (
              <li key={s.step} className="grid gap-1">
                <div className="flex items-center gap-2">
                  {s.ok ? (
                    <Check className="size-4 shrink-0 text-green-600" aria-label={t("connections.test.ok")} />
                  ) : (
                    <X className="size-4 shrink-0 text-destructive" aria-label={t("connections.test.not_ok")} />
                  )}
                  <span className={cn(!s.ok && "font-medium text-destructive")}>
                    {t(`connections.test.step.${s.step}`)}
                  </span>
                  <span className="ml-auto text-xs text-muted-foreground tabular-nums">
                    {t("connections.test.elapsed", { ms: s.elapsed_ms })}
                  </span>
                </div>
                {s.error ? (
                  <div role="alert" className="grid gap-1 pl-6 text-destructive">
                    <p>{errorText(s.error)}</p>
                    {s.error.code === HOST_KEY_MISMATCH ? <HostKeyMismatchDetails error={s.error} /> : null}
                  </div>
                ) : null}
                {s.warnings.map((w, i) => (
                  // Two warnings can share a code (e.g. one per host): key by position.
                  <p key={i} className="flex items-start gap-1 pl-6 text-amber-600 dark:text-amber-400">
                    <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
                    {errorText(w)}
                  </p>
                ))}
              </li>
            ))}
          </ol>
          <p className={passed ? "text-green-700 dark:text-green-400" : "text-destructive"}>
            {passed ? t("connections.test.passed") : t("connections.test.failed")}
            {report.server
              ? ` ${t("connections.test.server", { product: report.server.product, version: report.server.version })}`
              : null}
          </p>
        </>
      ) : null}
    </section>
  );
}
