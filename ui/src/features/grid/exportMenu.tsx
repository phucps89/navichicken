import { save } from "@tauri-apps/plugin-dialog";
import { Download } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { buttonVariants } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { commands, type ExportFormat } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";

type Status = { kind: "idle" } | { kind: "running" } | { kind: "done"; rows: number; truncated: boolean } | { kind: "error"; error: unknown };

/**
 * "Export" for a buffered result: CSV (UTF-8 with BOM, opens in Excel with
 * Vietnamese intact) or JSON. The file is chosen in the native save dialog
 * and written by the backend from the full values, not the grid's previews.
 */
export function ExportMenu({ resultId, baseName }: { resultId: string; baseName: string }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [status, setStatus] = useState<Status>({ kind: "idle" });

  const run = async (format: ExportFormat) => {
    const ext = format === "csv" ? "csv" : "json";
    const path = await save({
      defaultPath: `${baseName}.${ext}`,
      filters: [{ name: format === "csv" ? t("grid.export.csv_filter") : t("grid.export.json_filter"), extensions: [ext] }],
    });
    if (!path) return;
    setStatus({ kind: "running" });
    try {
      const summary = await call(commands.exportResult(resultId, format, path));
      setStatus({
        kind: "done",
        rows: summary.rows,
        truncated: summary.warnings.some((w) => w.code === "export.result_truncated"),
      });
    } catch (error) {
      setStatus({ kind: "error", error });
    }
  };

  return (
    <span className="flex items-center gap-2">
      <DropdownMenu>
        <DropdownMenuTrigger
          className={buttonVariants({ variant: "ghost", size: "sm", className: "h-6 px-2 text-xs" })}
          disabled={status.kind === "running"}
        >
          <Download className="size-3" aria-hidden />
          {t("grid.export.button")}
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem onSelect={() => void run("csv")}>{t("grid.export.csv")}</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => void run("json")}>{t("grid.export.json")}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {status.kind === "running" ? <span className="text-xs text-muted-foreground">{t("grid.export.running")}</span> : null}
      {status.kind === "done" ? (
        <span role="status" className="text-xs text-muted-foreground">
          {t("grid.export.done", { count: status.rows })}
          {status.truncated ? ` · ${t("grid.export.truncated")}` : null}
        </span>
      ) : null}
      {status.kind === "error" ? (
        <span role="alert" className="text-xs text-destructive">
          {errorText(status.error)}
        </span>
      ) : null}
    </span>
  );
}
