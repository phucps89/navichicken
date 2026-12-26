import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import type { Column_Serialize as Column, Table_Serialize as Table, ValidationIssue } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import {
  addColumn,
  checksMentioningColumn,
  elementMarks,
  isReadOnly,
  isReadOnlyColumn,
  moveColumn,
  removeColumn,
  removedElements,
  togglePrimaryKeyColumn,
  updateColumn,
} from "./designModel";
import type { TableDesignState } from "./designTabState";

const HEADERS = ["name", "type", "nullable", "default"] as const;
const PLACED_FIELDS = ["name", "data_type", "default", ""];

interface Props {
  design: TableDesignState;
  /** Replaces the draft with `edit`'s result; `false` when the edit was refused or changed nothing. */
  onEdit: (edit: (draft: Table) => Table) => boolean;
  onRestore: (columnId: string) => void;
  /** Sets a column's default; `expression` is its toggle, kept while the value is empty. */
  onDefault: (columnId: string, value: Column["default"], expression: boolean) => void;
  locked: boolean;
  /** Issues of the current draft only, keyed as `issuesByElement` does. */
  issues: Map<string, ValidationIssue[]>;
  suggestions: string[];
  /** The tab is the one shown. */
  active: boolean;
  id: string;
}

export function ColumnsGrid({ design, onEdit, onRestore, onDefault, locked, issues, suggestions, active, id }: Props) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { draft, original } = design;
  const [selected, setSelected] = useState<string | null>(null);
  const [added, setAdded] = useState<string | null>(null);
  const [refused, setRefused] = useState<"rename_refused" | "pk_needs_name" | null>(null);
  const grid = useRef<HTMLDivElement>(null);
  // A hidden tab keeps the focus in some webviews: blur, so that a typed name is committed.
  useEffect(() => {
    const focused = document.activeElement;
    if (!active && focused instanceof HTMLElement && grid.current?.contains(focused)) focused.blur();
  }, [active]);
  const pg = draft.table.schema !== null;
  const marks = elementMarks(original, draft);
  const at = draft.columns.findIndex((c) => c.id === selected);
  const removed = removedElements(original, draft).filter((r) => r.kind === "column");
  const reorder = design.capabilities.reorder_columns;
  const pkLocked = draft.primary_key !== null && isReadOnly(draft.primary_key);
  const messages = (list: ValidationIssue[]) => list.map((i) => errorText({ ...i, detail: null })).join(" ");

  // No issue is dropped: whatever has no cell here is listed above the grid.
  const placed = new Set(draft.columns.flatMap((c) => PLACED_FIELDS.map((field) => `${c.id}:${field}`)));
  const unplaced = [...issues].filter(([key]) => !placed.has(key)).flatMap(([, list]) => list);

  // MySQL refuses to rename a column a CHECK uses; the check text is left as it is.
  const checkRenames = pg
    ? []
    : draft.columns.filter((c) => {
        const was = original?.columns.find((o) => o.id === c.id)?.name;
        return was !== undefined && was !== c.name && checksMentioningColumn(draft, was).length > 0;
      });

  const patch = (columnId: string, value: Partial<Column>) => {
    setRefused(null);
    return onEdit((d) => updateColumn(d, columnId, value));
  };

  const setDefault = (columnId: string, value: Column["default"], expression: boolean) => {
    setRefused(null);
    onDefault(columnId, value, expression);
  };

  const add = () => {
    let newId = "";
    onEdit((d) => {
      const next = addColumn(d, selected ?? undefined);
      newId = next.id;
      return next.draft;
    });
    setSelected(newId);
    setAdded(newId);
  };

  const row = (column: Column, index: number) => {
    const label = column.name || `#${index + 1}`;
    const field = (name: string) => t("table_design.field_label", { column: label, field: name });
    const readOnly = isReadOnlyColumn(column) || isReadOnly(column);
    const disabled = locked || readOnly;
    const reason = isReadOnlyColumn(column)
      ? t("table_design.read_only_generated")
      : readOnly
        ? t("table_design.read_only_unsupported", { attributes: column.unsupported.join(", ") })
        : null;
    const at = (name: string) => issues.get(`${column.id}:${name}`);
    const rowNote = `${id}-${column.id}-row`;
    const describe = (name: string) =>
      [at(name) ? `${id}-${column.id}-${name}` : "", reason || at("") ? rowNote : ""].join(" ").trim() || undefined;
    const invalid = (name: string) => ({ "aria-invalid": at(name) !== undefined, "aria-describedby": describe(name) });
    const error = (name: string) => {
      const list = at(name);
      return list ? (
        <p id={`${id}-${column.id}-${name}`} className="text-xs text-destructive">
          {messages(list)}
        </p>
      ) : null;
    };
    const value = column.default;
    const text = value === null ? "" : value.kind === "literal" ? value.value : value.sql;
    const isExpression = value ? value.kind === "expression" : (design.expressionDefaults?.includes(column.id) ?? false);
    const mark = marks.get(column.id);
    return (
      <tr key={column.id} className={column.id === selected ? "bg-accent/50" : undefined} onFocus={() => setSelected(column.id)}>
        <td className="px-1">
          <Button
            type="button"
            size="xs"
            variant="ghost"
            aria-label={t("table_design.select_column", { name: label })}
            aria-pressed={column.id === selected}
            onClick={() => setSelected(column.id)}
          >
            {index + 1}
          </Button>
        </td>
        <td className="px-1 py-0.5">
          <NameInput
            value={column.name}
            autoFocus={column.id === added}
            disabled={disabled}
            aria-label={field(t("table_design.col.name"))}
            {...invalid("name")}
            onCommit={(name) => {
              if (!patch(column.id, { name })) setRefused("rename_refused");
            }}
          />
          {error("name")}
        </td>
        <td className="px-1">
          <Input
            className="h-7 min-w-32"
            list={`${id}-types`}
            value={column.data_type}
            disabled={disabled}
            aria-label={field(t("table_design.col.type"))}
            {...invalid("data_type")}
            onChange={(e) => patch(column.id, { data_type: e.target.value })}
          />
          {error("data_type")}
        </td>
        <td className="px-1 text-center">
          <input
            type="checkbox"
            checked={column.nullable}
            disabled={disabled}
            aria-label={field(t("table_design.col.nullable"))}
            onChange={(e) => patch(column.id, { nullable: e.target.checked })}
          />
        </td>
        <td className="px-1">
          <div className="flex items-center gap-1">
            {/* No default, and an empty string as default, are different things. */}
            <Input
              className="h-7 min-w-28"
              value={text}
              placeholder={t(value === null ? "table_design.no_default" : "table_design.empty_string")}
              disabled={disabled}
              aria-label={field(t("table_design.col.default"))}
              {...invalid("default")}
              onChange={(e) => {
                const next = e.target.value;
                // An emptied expression is no default; an emptied literal is ''.
                setDefault(
                  column.id,
                  !isExpression ? { kind: "literal", value: next } : next === "" ? null : { kind: "expression", sql: next },
                  isExpression,
                );
              }}
            />
            <label className="flex items-center gap-0.5 text-xs">
              <input
                type="checkbox"
                checked={isExpression}
                // Not on a '' default: ticking would drop it.
                disabled={disabled || (value?.kind === "literal" && value.value === "")}
                aria-label={field(t("table_design.expression"))}
                onChange={(e) => {
                  const on = e.target.checked;
                  const next: Column["default"] =
                    value === null || text === "" ? null : on ? { kind: "expression", sql: text } : { kind: "literal", value: text };
                  setDefault(column.id, next, on);
                }}
              />
              {t("table_design.expression")}
            </label>
            {value !== null ? (
              <Button
                type="button"
                size="xs"
                variant="ghost"
                disabled={disabled}
                aria-label={field(t("table_design.remove_default"))}
                title={t("table_design.remove_default")}
                onClick={() => setDefault(column.id, null, isExpression)}
              >
                {"×"}
              </Button>
            ) : null}
          </div>
          {error("default")}
        </td>
        <td className="px-1 text-center">
          {pg ? (
            <NativeSelect
              className="h-7"
              value={column.identity ?? ""}
              disabled={disabled}
              aria-label={field(t("table_design.col.identity"))}
              onChange={(e) => patch(column.id, { identity: (e.target.value || null) as Column["identity"] })}
            >
              <option value="">{t("table_design.identity.none")}</option>
              <option value="always">{t("table_design.identity.always")}</option>
              <option value="by_default">{t("table_design.identity.by_default")}</option>
            </NativeSelect>
          ) : (
            <input
              type="checkbox"
              checked={column.auto_increment}
              disabled={disabled}
              aria-label={field(t("table_design.col.auto_increment"))}
              onChange={(e) => patch(column.id, { auto_increment: e.target.checked })}
            />
          )}
        </td>
        <td className="px-1 text-center">
          <input
            type="checkbox"
            checked={draft.primary_key?.columns.includes(column.name) ?? false}
            disabled={disabled || pkLocked}
            title={pkLocked ? t("table_design.pk_read_only") : undefined}
            aria-label={field(t("table_design.col.primary_key"))}
            onChange={() => setRefused(onEdit((d) => togglePrimaryKeyColumn(d, column.id)) ? null : "pk_needs_name")}
          />
        </td>
        <td className="px-1">
          <Input
            className="h-7 min-w-32"
            value={column.comment ?? ""}
            disabled={disabled}
            aria-label={field(t("table_design.col.comment"))}
            onChange={(e) => patch(column.id, { comment: e.target.value || null })}
          />
        </td>
        <td className="px-1 text-xs whitespace-nowrap">
          {mark ? <span className="font-medium">{t(`table_design.mark.${mark}`)}</span> : null}
          {reason || at("") ? (
            <div id={rowNote} className="max-w-64 whitespace-normal">
              {reason ? <p className="text-muted-foreground">{reason}</p> : null}
              {at("") ? <p className="text-destructive">{messages(at("")!)}</p> : null}
            </div>
          ) : null}
        </td>
      </tr>
    );
  };

  return (
    <div ref={grid} className="flex flex-col gap-2">
      {unplaced.length > 0 ? (
        <ul aria-label={t("table_design.issues")} className="text-xs text-destructive">
          {unplaced.map((issue, i) => (
            <li key={i}>{messages([issue])}</li>
          ))}
        </ul>
      ) : null}
      {refused ? (
        <p role="alert" className="text-xs text-destructive">
          {t(`table_design.${refused}`)}
        </p>
      ) : null}
      {checkRenames.length > 0 ? (
        <p role="alert" className="text-xs text-destructive">
          {t("table_design.rename_check_warning", { columns: checkRenames.map((c) => c.name).join(", ") })}
        </p>
      ) : null}
      <datalist id={`${id}-types`}>
        {suggestions.map((type) => (
          <option key={type} value={type} />
        ))}
      </datalist>
      <div className="overflow-x-auto">
        <table aria-label={t("table_design.sub.columns")} className="w-full text-left text-sm">
          <thead className="text-xs text-muted-foreground">
            <tr>
              <th className="px-1">{"#"}</th>
              {HEADERS.map((header) => (
                <th key={header} className="px-1">
                  {t(`table_design.col.${header}`)}
                </th>
              ))}
              <th className="px-1">{t(pg ? "table_design.col.identity" : "table_design.col.auto_increment")}</th>
              <th className="px-1">{t("table_design.col.primary_key")}</th>
              <th className="px-1">{t("table_design.col.comment")}</th>
              <th className="px-1">{t("table_design.col.mark")}</th>
            </tr>
          </thead>
          <tbody>{draft.columns.map(row)}</tbody>
        </table>
      </div>
      <div className="flex flex-wrap items-center gap-1">
        <Button type="button" size="xs" variant="outline" disabled={locked} onClick={add}>
          {t("table_design.add_column")}
        </Button>
        {(["up", "down"] as const).map((dir) => (
          // A disabled button gets no pointer events: the tooltip is on the wrapper.
          <span key={dir} title={reorder ? undefined : t("table_design.reorder_unsupported_pg")}>
            <Button
              type="button"
              size="xs"
              variant="outline"
              aria-label={t(`table_design.move_${dir}`)}
              aria-describedby={reorder ? undefined : `${id}-reorder`}
              disabled={locked || !reorder || at < 0 || at === (dir === "up" ? 0 : draft.columns.length - 1)}
              onClick={() => onEdit((d) => moveColumn(d, selected!, dir))}
            >
              {dir === "up" ? "↑" : "↓"}
            </Button>
          </span>
        ))}
        {reorder ? null : (
          <span id={`${id}-reorder`} className="sr-only">
            {t("table_design.reorder_unsupported_pg")}
          </span>
        )}
        <Button
          type="button"
          size="xs"
          variant="outline"
          disabled={locked || at < 0}
          onClick={() => onEdit((d) => removeColumn(d, selected!))}
        >
          {t("table_design.remove")}
        </Button>
      </div>
      {removed.length > 0 ? (
        <ul aria-label={t("table_design.removed_columns")} className="text-xs">
          {removed.map((r) => (
            <li key={r.id} className="flex items-center gap-2">
              <span className="line-through">{r.name}</span>
              <Button
                type="button"
                size="xs"
                variant="link"
                disabled={locked}
                aria-label={t("table_design.undo_remove_named", { name: r.name })}
                onClick={() => onRestore(r.id)}
              >
                {t("table_design.undo_remove")}
              </Button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

/**
 * A name is committed on blur or Enter, never per keystroke (the keys follow
 * each committed name).
 */
function NameInput({
  value,
  onCommit,
  ...props
}: Omit<React.ComponentProps<typeof Input>, "value"> & { value: string; onCommit: (name: string) => void }) {
  const [typed, setTyped] = useState<string | null>(null);
  const commit = () => {
    if (typed === null) return;
    setTyped(null);
    if (typed !== value) onCommit(typed);
  };
  return (
    <Input
      className="h-7 min-w-32"
      value={typed ?? value}
      onChange={(e) => setTyped(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        // Enter also ends an IME composition (Vietnamese input), which is not a commit.
        if (e.key === "Enter" && !e.nativeEvent.isComposing) commit();
      }}
      {...props}
    />
  );
}
