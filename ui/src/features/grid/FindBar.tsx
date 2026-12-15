import { ChevronDown, ChevronUp, TriangleAlert, X } from "lucide-react";
import { type KeyboardEvent, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { useErrorText } from "@/ipc/client";
import { matches } from "@/lib/shortcuts";
import type { GridFind } from "./useGridFind";

/**
 * The grid's find bar (⌘/Ctrl+F in a grid): the text, "Match case", the
 * column to search, the match counter ("k/N") and ▲ ▼ to move through the
 * matches (Enter / Shift+Enter in the text, wrapping around); Escape or ×
 * closes it. `focusToken` changes each time the bar is asked for again:
 * the text is focused and selected.
 */
export function FindBar({
  find,
  columns,
  focusToken,
  partial,
  pendingEdits,
  onClose,
}: {
  find: GridFind;
  columns: string[];
  focusToken: number;
  /** Only some rows are loaded (the table tab): they are the ones searched. */
  partial: boolean;
  /** The grid has pending changes: they are not searched. */
  pendingEdits: boolean;
  onClose: () => void;
}) {
  const { t, i18n } = useTranslation();
  const errorText = useErrorText();
  // `Input` does not forward refs (React 18): the text field is found in the bar.
  const bar = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const input = bar.current?.querySelector<HTMLInputElement>('[data-slot="input"]');
    input?.focus();
    input?.select();
  }, [focusToken]);
  const { options, found, current } = find;
  const total = found?.matches.length ?? 0;
  const number = (n: number) => new Intl.NumberFormat(i18n.language).format(n);
  const counter =
    found === null
      ? null
      : total === 0
        ? t("grid.find.no_results")
        : t(found.capped ? "grid.find.counter_capped" : "grid.find.counter", {
            current: number(current + 1),
            total: number(total),
          });

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (e.shiftKey) find.previous();
      else find.next();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    } else if (matches("grid.find", e)) {
      e.preventDefault();
      e.currentTarget.select();
    }
  };

  return (
    <div ref={bar} role="search" aria-label={t("grid.find.label")} className="flex flex-wrap items-center gap-1.5 border-b px-2 py-1 text-xs">
      <Input
        value={options.text}
        onChange={(e) => find.setOptions({ text: e.target.value })}
        onKeyDown={onKeyDown}
        placeholder={t("grid.find.placeholder")}
        aria-label={t("grid.find.text")}
        title={t("grid.find.scope_hint")}
        className="h-6 w-56 px-2 text-xs md:text-xs"
      />
      <span role="status" aria-live="polite" className="min-w-16 text-muted-foreground tabular-nums">
        {counter}
      </span>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="size-6"
        disabled={total === 0}
        aria-label={t("grid.find.previous")}
        title={t("grid.find.previous")}
        onClick={find.previous}
      >
        <ChevronUp className="size-3.5" aria-hidden />
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="size-6"
        disabled={total === 0}
        aria-label={t("grid.find.next")}
        title={t("grid.find.next")}
        onClick={find.next}
      >
        <ChevronDown className="size-3.5" aria-hidden />
      </Button>
      <label className="flex items-center gap-1">
        <input
          type="checkbox"
          checked={options.matchCase}
          onChange={(e) => find.setOptions({ matchCase: e.target.checked })}
          className="size-3.5 accent-primary"
        />
        {t("grid.find.match_case")}
      </label>
      <NativeSelect
        aria-label={t("grid.find.column")}
        value={options.column === null ? "" : String(options.column)}
        onChange={(e) => find.setOptions({ column: e.target.value === "" ? null : Number(e.target.value) })}
        className="h-6 w-40 px-1 py-0 text-xs md:text-xs"
      >
        <option value="">{t("grid.find.all_columns")}</option>
        {columns.map((name, i) => (
          <option key={i} value={String(i)}>
            {name}
          </option>
        ))}
      </NativeSelect>
      {partial ? <span className="text-muted-foreground">{t("grid.find.loaded_rows_only")}</span> : null}
      {pendingEdits ? (
        <span className="flex items-center gap-1 text-muted-foreground" title={t("grid.find.pending_hint")}>
          <TriangleAlert className="size-3.5 text-amber-600 dark:text-amber-400" aria-hidden />
          {t("grid.find.pending_short")}
        </span>
      ) : null}
      {find.error ? (
        <span role="alert" className="text-destructive">
          {errorText(find.error)}
        </span>
      ) : null}
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="ml-auto size-6"
        aria-label={t("grid.find.close")}
        title={t("grid.find.close")}
        onClick={onClose}
      >
        <X className="size-3.5" aria-hidden />
      </Button>
    </div>
  );
}
