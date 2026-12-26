import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import type { Index_Serialize as Index, IndexPart_Serialize as IndexPart } from "@/ipc/bindings";
import { addIndex, elementMarks, isReadOnly, removedElements, removeIndex, updateIndex } from "./designModel";
import { ColumnPicker, columnNames, ElementCard, type PanelProps, RemovedList } from "./panelParts";

const METHODS = {
  mysql: ["BTREE", "HASH", "FULLTEXT", "SPATIAL"],
  pg: ["btree", "hash", "gin", "gist", "brin"],
};

export function IndexesPanel({ design, locked, issues, onEdit, onRestore, id }: PanelProps) {
  const { t } = useTranslation();
  const { draft, original } = design;
  const pg = draft.table.schema !== null;
  const marks = elementMarks(original, draft);

  const card = (index: Index, at: number) => {
    const label = index.name || `#${at + 1}`;
    const field = (name: string) => t("table_design.field_label", { column: label, field: name });
    const patch = (value: Partial<Index>) => onEdit((d) => updateIndex(d, index.id, value));
    const parts = (next: IndexPart[]) => patch({ parts: next });
    const part = (i: number, value: Partial<IndexPart>) => parts(index.parts.map((p, j) => (j === i ? { ...p, ...value } : p)));
    const reason = isReadOnly(index)
      ? t("table_design.read_only_unsupported", { attributes: index.unsupported.join(", ") })
      : index.predicate !== null
        ? t("table_design.read_only_predicate", { predicate: index.predicate })
        : null;
    const methods = METHODS[pg ? "pg" : "mysql"];
    return (
      <ElementCard
        key={index.id}
        id={id}
        element={index.id}
        label={label}
        mark={marks.get(index.id)}
        issues={issues}
        reason={reason}
        locked={locked}
        removeLabel={t("table_design.index.remove", { name: label })}
        onRemove={() => onEdit((d) => removeIndex(d, index.id))}
      >
        <Input
          className="h-7 w-48"
          value={index.name}
          placeholder={t("table_design.col.name")}
          aria-label={field(t("table_design.col.name"))}
          aria-invalid={issues.has(`${index.id}:name`)}
          onChange={(e) => patch({ name: e.target.value })}
        />
        <label className="flex items-center gap-1 text-xs">
          <input
            type="checkbox"
            checked={index.unique}
            disabled={index.is_constraint}
            aria-label={field(t("table_design.index.unique"))}
            onChange={(e) => patch({ unique: e.target.checked })}
          />
          {t("table_design.index.unique")}
        </label>
        {index.is_constraint ? <span className="text-xs font-medium">{t("table_design.index.constraint")}</span> : null}
        <NativeSelect
          className="h-7 w-auto"
          value={index.method ?? ""}
          aria-label={field(t("table_design.index.method"))}
          onChange={(e) => patch({ method: e.target.value || null })}
        >
          <option value="">{t("table_design.default_choice")}</option>
          {[...new Set([...methods, ...(index.method ? [index.method] : [])])].map((method) => (
            <option key={method} value={method}>
              {method}
            </option>
          ))}
        </NativeSelect>
        <ColumnPicker
          prefix={label}
          addLabel={t("table_design.add_column")}
          items={index.parts.map((p) => p.column ?? p.expression ?? "")}
          options={columnNames(draft)}
          onAdd={(column) => parts([...index.parts, { column, expression: null, length: null, descending: false }])}
          onUp={(i) => parts(index.parts.toSpliced(i - 1, 2, index.parts[i]!, index.parts[i - 1]!))}
          onRemove={(i) => parts(index.parts.toSpliced(i, 1))}
          extra={(i) => {
            const p = index.parts[i]!;
            const name = p.column ?? p.expression ?? "";
            return (
              <>
                {pg || p.column === null ? null : (
                  <Input
                    type="number"
                    min={1}
                    className="h-6 w-20"
                    value={p.length ?? ""}
                    placeholder={t("table_design.index.length")}
                    aria-label={field(t("table_design.index.length_of", { name }))}
                    onChange={(e) => {
                      const length = Number(e.target.value);
                      part(i, { length: Number.isInteger(length) && length > 0 ? length : null });
                    }}
                  />
                )}
                <label className="flex items-center gap-0.5">
                  <input
                    type="checkbox"
                    checked={p.descending}
                    aria-label={field(t("table_design.index.descending_of", { name }))}
                    onChange={(e) => part(i, { descending: e.target.checked })}
                  />
                  {t("table_design.index.descending")}
                </label>
              </>
            );
          }}
        />
      </ElementCard>
    );
  };

  return (
    <div className="flex flex-col gap-2">
      {draft.indexes.map(card)}
      <div>
        <Button type="button" size="xs" variant="outline" disabled={locked} onClick={() => onEdit((d) => addIndex(d).draft)}>
          {t("table_design.index.add")}
        </Button>
      </div>
      <RemovedList
        label={t("table_design.index.removed")}
        removed={removedElements(original, draft).filter((r) => r.kind === "index")}
        locked={locked}
        onRestore={onRestore}
      />
    </div>
  );
}
