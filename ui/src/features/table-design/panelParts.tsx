import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { NativeSelect } from "@/components/ui/native-select";
import type { Table_Serialize as Table, ValidationIssue } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import type { RemovedElement } from "./designModel";
import type { TableDesignState } from "./designTabState";

/** What every sub-tab panel gets; `onEdit` and `issues` are as in `ColumnsGrid`. */
export interface PanelProps {
  design: TableDesignState;
  locked: boolean;
  issues: Map<string, ValidationIssue[]>;
  onEdit: (edit: (draft: Table) => Table) => boolean;
  onRestore: (kind: RemovedElement["kind"], id: string) => void;
  /** Prefix of the element ids this panel creates. */
  id: string;
}

/** The names a key can use: a column without a name of its own cannot be referred to. */
export const columnNames = (table: Table): string[] => [...new Set(table.columns.map((c) => c.name).filter(Boolean))];

/**
 * One index, key or check: its issues and read-only reason are on it. A
 * read-only element's controls are disabled, but it can still be removed.
 */
export function ElementCard({
  id,
  element,
  label,
  mark,
  issues,
  reason,
  frozen = false,
  locked,
  removeLabel,
  onRemove,
  children,
}: {
  id: string;
  element: string;
  label: string;
  mark: "new" | "renamed" | "changed" | undefined;
  issues: Map<string, ValidationIssue[]>;
  reason: string | null;
  /** Disabled for a reason the panel states itself. */
  frozen?: boolean;
  locked: boolean;
  removeLabel: string;
  onRemove: () => void;
  children: React.ReactNode;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  // Whatever the field: nothing about this element is dropped.
  const own = [...issues].filter(([key]) => key.startsWith(`${element}:`)).flatMap(([, list]) => list);
  const note = `${id}-${element}-note`;
  return (
    <div role="group" aria-label={label} aria-describedby={reason || own.length ? note : undefined} className="rounded-md border p-2">
      <div className="flex items-start gap-2">
        <fieldset disabled={locked || frozen || reason !== null} className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          {children}
        </fieldset>
        {mark ? <span className="text-xs font-medium">{t(`table_design.mark.${mark}`)}</span> : null}
        <Button type="button" size="xs" variant="outline" disabled={locked} aria-label={removeLabel} onClick={onRemove}>
          {t("table_design.remove_element")}
        </Button>
      </div>
      {reason || own.length ? (
        <div id={note} className="mt-1 text-xs">
          {reason ? <p className="text-muted-foreground">{reason}</p> : null}
          {own.map((issue, i) => (
            <p key={i} className="text-destructive">
              {errorText({ ...issue, detail: null })}
            </p>
          ))}
        </div>
      ) : null}
    </div>
  );
}

/** An ordered choice of columns: picking appends, ↑ moves earlier. */
export function ColumnPicker({
  prefix,
  addLabel,
  items,
  options,
  onAdd,
  onUp,
  onRemove,
  extra,
}: {
  /** The element's name, for the controls' labels. */
  prefix: string;
  addLabel: string;
  items: string[];
  options: string[];
  onAdd: (name: string) => void;
  onUp: (index: number) => void;
  onRemove: (index: number) => void;
  extra?: (index: number) => React.ReactNode;
}) {
  const { t } = useTranslation();
  const field = (name: string) => t("table_design.field_label", { column: prefix, field: name });
  return (
    <div className="flex flex-wrap items-center gap-1">
      <ol className="flex flex-wrap gap-1">
        {items.map((item, i) => (
          <li key={i} className="flex items-center gap-1 rounded border px-1 text-xs">
            <span>{item}</span>
            {extra?.(i)}
            <Button type="button" size="xs" variant="ghost" disabled={i === 0} aria-label={field(t("table_design.move_named_up", { name: item }))} onClick={() => onUp(i)}>
              {"↑"}
            </Button>
            <Button type="button" size="xs" variant="ghost" aria-label={field(t("table_design.remove_named", { name: item }))} onClick={() => onRemove(i)}>
              {"×"}
            </Button>
          </li>
        ))}
      </ol>
      <NativeSelect className="h-7 w-auto" value="" aria-label={field(addLabel)} onChange={(e) => onAdd(e.target.value)}>
        <option value="" disabled>
          {addLabel}
        </option>
        {options
          .filter((name) => !items.includes(name))
          .map((name) => (
            <option key={name} value={name}>
              {name}
            </option>
          ))}
      </NativeSelect>
    </div>
  );
}

export function RemovedList({
  label,
  removed,
  locked,
  onRestore,
}: {
  label: string;
  removed: RemovedElement[];
  locked: boolean;
  onRestore: (kind: RemovedElement["kind"], id: string) => void;
}) {
  const { t } = useTranslation();
  if (removed.length === 0) return null;
  return (
    <ul aria-label={label} className="text-xs">
      {removed.map((r) => (
        <li key={r.id} className="flex items-center gap-2">
          <span className="line-through">{r.name}</span>
          <Button
            type="button"
            size="xs"
            variant="link"
            disabled={locked}
            aria-label={t("table_design.undo_remove_named", { name: r.name })}
            onClick={() => onRestore(r.kind, r.id)}
          >
            {t("table_design.undo_remove")}
          </Button>
        </li>
      ))}
    </ul>
  );
}
