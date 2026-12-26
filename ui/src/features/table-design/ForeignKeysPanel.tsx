import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { explorerKeys, useObjects } from "@/features/explorer/queries";
import { commands, type FkAction, type ForeignKey_Serialize as ForeignKey, type TableRef_Serialize as TableRef } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { addForeignKey, elementMarks, isReadOnly, removedElements, removeForeignKey, updateForeignKey } from "./designModel";
import { ColumnPicker, columnNames, ElementCard, type PanelProps, RemovedList } from "./panelParts";

const ACTIONS: FkAction[] = ["no_action", "restrict", "cascade", "set_null", "set_default"];
/** The option of a referenced table outside this database or schema. */
const ELSEWHERE = "\u0000";

type Props = PanelProps & {
  connId: string;
  /** Metadata is only read for a shown tab with a usable connection. */
  enabled: boolean;
};

export function ForeignKeysPanel(props: Props) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { design, locked, onEdit, onRestore, connId, enabled } = props;
  const { draft, original } = design;
  const tables = useObjects(connId, { database: draft.table.database, schema: draft.table.schema, kind: "Table" }, enabled);
  const names = tables.data?.map((o) => o.name) ?? [];
  const marks = elementMarks(original, draft);

  return (
    <div className="flex flex-col gap-2">
      {tables.error ? <p className="text-xs text-destructive">{errorText(tables.error)}</p> : null}
      {draft.foreign_keys.map((fk, i) => (
        <FkCard key={fk.id} {...props} fk={fk} label={fk.name || `#${i + 1}`} tables={names} mark={marks.get(fk.id)} />
      ))}
      <div>
        <Button type="button" size="xs" variant="outline" disabled={locked} onClick={() => onEdit((d) => addForeignKey(d).draft)}>
          {t("table_design.fk.add")}
        </Button>
      </div>
      <RemovedList
        label={t("table_design.fk.removed")}
        removed={removedElements(original, draft).filter((r) => r.kind === "foreign_key")}
        locked={locked}
        onRestore={onRestore}
      />
      {draft.referenced_by.length > 0 ? (
        <section className="text-xs">
          <h3 className="font-medium">{t("table_design.fk.referenced_by")}</h3>
          <ul aria-label={t("table_design.fk.referenced_by")}>
            {draft.referenced_by.map((inbound) => (
              <li key={`${inbound.table.schema}.${inbound.table.name}.${inbound.name}`}>
                {`${inbound.name}: ${qualified(inbound.table, draft.table)} (${inbound.columns.join(", ")}) → (${inbound.ref_columns.join(", ")})`}
              </li>
            ))}
          </ul>
        </section>
      ) : null}
    </div>
  );
}

const sameScope = (a: TableRef, b: TableRef) => a.database === b.database && a.schema === b.schema;
const qualified = (ref: TableRef, here: TableRef) => (sameScope(ref, here) ? ref.name : `${ref.schema ?? ref.database}.${ref.name}`);

function FkCard({
  design,
  locked,
  issues,
  onEdit,
  id,
  connId,
  enabled,
  fk,
  label,
  tables,
  mark,
}: Props & { fk: ForeignKey; label: string; tables: string[]; mark: "new" | "renamed" | "changed" | undefined }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { draft } = design;
  const here = sameScope(fk.ref_table, draft.table);
  // A self-reference uses the draft's columns: new and renamed ones are only there.
  const self = here && fk.ref_table.name !== "" && fk.ref_table.name === draft.table.name;
  const columns = useQuery({
    queryKey: [...explorerKeys.connection(connId), "columns", fk.ref_table.database, fk.ref_table.schema, fk.ref_table.name],
    queryFn: () => call(commands.listColumns(connId, fk.ref_table)),
    enabled: enabled && !self && fk.ref_table.name !== "",
  });
  const field = (name: string) => t("table_design.field_label", { column: label, field: name });
  const patch = (value: Partial<ForeignKey>) => onEdit((d) => updateForeignKey(d, fk.id, value));
  const options = [...new Set([...tables, draft.table.name, here ? fk.ref_table.name : ""])].filter(Boolean);
  const list = (key: "columns" | "ref_columns", addLabel: string, available: string[]) => (
    <ColumnPicker
      prefix={label}
      addLabel={addLabel}
      items={fk[key]}
      options={available}
      onAdd={(name) => patch({ [key]: [...fk[key], name] })}
      onUp={(i) => patch({ [key]: fk[key].toSpliced(i - 1, 2, fk[key][i]!, fk[key][i - 1]!) })}
      onRemove={(i) => patch({ [key]: fk[key].toSpliced(i, 1) })}
    />
  );
  const action = (key: "on_delete" | "on_update") => (
    <label className="flex items-center gap-1 text-xs">
      {t(`table_design.fk.${key}`)}
      <NativeSelect
        className="h-7 w-auto"
        value={fk[key]}
        aria-label={field(t(`table_design.fk.${key}`))}
        onChange={(e) => patch({ [key]: e.target.value as FkAction })}
      >
        {ACTIONS.map((a) => (
          <option key={a} value={a}>
            {t(`table_design.fk.action.${a}`)}
          </option>
        ))}
      </NativeSelect>
    </label>
  );
  return (
    <ElementCard
      id={id}
      element={fk.id}
      label={label}
      mark={mark}
      issues={issues}
      reason={isReadOnly(fk) ? t("table_design.read_only_unsupported", { attributes: fk.unsupported.join(", ") }) : null}
      locked={locked}
      removeLabel={t("table_design.fk.remove", { name: label })}
      onRemove={() => onEdit((d) => removeForeignKey(d, fk.id))}
    >
      <Input
        className="h-7 w-48"
        value={fk.name}
        placeholder={t("table_design.col.name")}
        aria-label={field(t("table_design.col.name"))}
        aria-invalid={issues.has(`${fk.id}:name`)}
        onChange={(e) => patch({ name: e.target.value })}
      />
      {list("columns", t("table_design.add_column"), columnNames(draft))}
      <NativeSelect
        className="h-7 w-auto"
        value={here ? fk.ref_table.name : ELSEWHERE}
        aria-label={field(t("table_design.fk.ref_table"))}
        onChange={(e) => {
          if (e.target.value !== ELSEWHERE) patch({ ref_table: { ...draft.table, name: e.target.value }, ref_columns: [] });
        }}
      >
        <option value="" disabled>
          {t("table_design.fk.ref_table")}
        </option>
        {here ? null : <option value={ELSEWHERE}>{qualified(fk.ref_table, draft.table)}</option>}
        {options.map((name) => (
          <option key={name} value={name}>
            {name}
          </option>
        ))}
      </NativeSelect>
      {list("ref_columns", t("table_design.fk.add_ref_column"), self ? columnNames(draft) : (columns.data?.map((c) => c.name) ?? []))}
      {columns.error ? <span className="text-xs text-destructive">{errorText(columns.error)}</span> : null}
      {action("on_delete")}
      {action("on_update")}
    </ElementCard>
  );
}
