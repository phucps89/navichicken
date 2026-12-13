import { Filter, Plus, X } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import type { ColumnFilterInput_Deserialize, DataSourceKind, FilterOp, SortSpec } from "@/ipc/bindings";
import { temporalKind } from "@/features/grid/temporal";
import { TemporalInput } from "@/features/grid/TemporalInput";
import { parseValueList } from "./valueList";
import { WhereInput } from "./WhereInput";
import { codeInputProps } from "@/lib/codeInput";

/** What the table data tab asks the server for (besides paging). */
export interface TableQuery {
  filters: ColumnFilterInput_Deserialize[];
  sort: SortSpec[];
  rawWhere: string;
}

const NO_SORT: SortSpec[] = [];

export const EMPTY_QUERY: TableQuery = { filters: [], sort: [], rawWhere: "" };

const OPS: FilterOp[] = ["Eq", "Ne", "Lt", "Le", "Gt", "Ge", "Like", "In", "NotIn", "IsNull", "IsNotNull"];
const NO_VALUE: FilterOp[] = ["IsNull", "IsNotNull"];
/** Operators whose value is a comma-separated list (see `parseValueList`). */
const LIST: FilterOp[] = ["In", "NotIn"];

interface DraftFilter {
  column: string;
  op: FilterOp;
  value: string;
}

function toQuery(filters: DraftFilter[], sortColumn: string, desc: boolean, rawWhere: string, applied: SortSpec[]): TableQuery {
  // The controls show the first sort column; untouched, the others (header Shift+click) are kept.
  const first = applied[0];
  const sort: SortSpec[] = !sortColumn
    ? []
    : first?.column === sortColumn && first.desc === desc
      ? applied
      : [{ column: sortColumn, desc }];
  return {
    filters: filters
      .filter((f) => f.column !== "")
      .map((f) => ({
        column: f.column,
        op: f.op,
        value: NO_VALUE.includes(f.op) || LIST.includes(f.op) ? null : { t: "text", v: f.value },
        values: LIST.includes(f.op) ? parseValueList(f.value).map((v) => ({ t: "text", v })) : [],
      })),
    sort,
    rawWhere,
  };
}

/**
 * Filters per column (sent as quoted identifiers and literals; `IN` /
 * `NOT IN` take a comma-separated list, see `parseValueList`), one sort
 * column and a free `WHERE` body (a one-line SQL field completing the
 * table's columns; Enter applies), applied together on the server. The
 * `WHERE` body must keep the query a plain read (the backend refuses
 * anything else).
 */
export function FilterBar({
  columns: columnInfo,
  disabled,
  disabledHint,
  onApply,
  kind = "MySql",
  sort: appliedSort = NO_SORT,
}: {
  /** The table's columns with their types (date / time columns get a picker). */
  columns: { name: string; dbType: string }[];
  disabled: boolean;
  disabledHint: string;
  onApply: (q: TableQuery) => void;
  /** The connection's dialect (WHERE highlighting and identifier quoting). */
  kind?: DataSourceKind;
  /** The sort in effect (also set by clicking column headers): the sort controls follow it. */
  sort?: SortSpec[];
}) {
  const { t } = useTranslation();
  const id = useId();
  const columns = columnInfo.map((c) => c.name);
  const temporalOf = (column: string) => temporalKind(columnInfo.find((c) => c.name === column)?.dbType ?? "");
  const [filters, setFilters] = useState<DraftFilter[]>([]);
  const [sortColumn, setSortColumn] = useState(appliedSort[0]?.column ?? "");
  const [desc, setDesc] = useState(appliedSort[0]?.desc ?? false);
  // A sort applied elsewhere (a header click) shows in the controls.
  const [shownSort, setShownSort] = useState(appliedSort);
  if (shownSort !== appliedSort) {
    setShownSort(appliedSort);
    setSortColumn(appliedSort[0]?.column ?? "");
    setDesc(appliedSort[0]?.desc ?? false);
  }
  const [rawWhere, setRawWhere] = useState("");
  const update = (i: number, patch: Partial<DraftFilter>) => setFilters((fs) => fs.map((f, j) => (j === i ? { ...f, ...patch } : f)));
  const apply = (where = rawWhere) => onApply(toQuery(filters, sortColumn, desc, where, appliedSort));

  return (
    <form
      className="grid gap-1 border-b px-2 py-1 text-xs"
      aria-label={t("table_data.filters")}
      onSubmit={(e) => {
        e.preventDefault();
        apply();
      }}
    >
      {filters.map((f, i) => (
        <div key={i} className="flex items-center gap-1">
          <NativeSelect
            aria-label={t("table_data.filter_column")}
            className="h-7 w-44 text-xs"
            value={f.column}
            onChange={(e) => update(i, { column: e.target.value })}
          >
            <option value="">{t("table_data.choose_column")}</option>
            {columns.map((c) => (
              <option key={c} value={c}>
                {c}
              </option>
            ))}
          </NativeSelect>
          <NativeSelect
            aria-label={t("table_data.filter_op")}
            className="h-7 w-36 text-xs"
            value={f.op}
            onChange={(e) => update(i, { op: e.target.value as FilterOp })}
          >
            {OPS.map((op) => (
              <option key={op} value={op}>
                {t(`table_data.op.${op}`)}
              </option>
            ))}
          </NativeSelect>
          {NO_VALUE.includes(f.op) ? null : LIST.includes(f.op) ? (
            <span className="grid gap-0.5">
              <Input
                {...codeInputProps}
                aria-label={t("table_data.filter_values")}
                aria-describedby={`${id}-list-hint-${i}`}
                className="h-7 w-72 text-xs"
                value={f.value}
                onChange={(e) => update(i, { value: e.target.value })}
              />
              <span id={`${id}-list-hint-${i}`} className="text-[11px] text-muted-foreground">
                {t("table_data.list_hint")}
              </span>
            </span>
          ) : temporalOf(f.column) ? (
            <TemporalInput
              kind={temporalOf(f.column)!}
              label={t("table_data.filter_value")}
              className="w-64"
              value={f.value}
              onChange={(value) => update(i, { value })}
            />
          ) : (
            <Input
              {...codeInputProps}
              aria-label={t("table_data.filter_value")}
              className="h-7 w-56 text-xs"
              value={f.value}
              onChange={(e) => update(i, { value: e.target.value })}
            />
          )}
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 px-1"
            aria-label={t("table_data.remove_filter")}
            title={t("table_data.remove_filter")}
            onClick={() => setFilters((fs) => fs.filter((_, j) => j !== i))}
          >
            <X className="size-3" />
          </Button>
        </div>
      ))}
      <div className="flex flex-wrap items-center gap-1">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-7 px-2 text-xs"
          onClick={() => setFilters((fs) => [...fs, { column: columns[0] ?? "", op: "Eq", value: "" }])}
        >
          <Plus className="size-3" aria-hidden />
          {t("table_data.add_filter")}
        </Button>
        <span className="ml-2 text-muted-foreground">{t("table_data.sort")}</span>
        <NativeSelect
          aria-label={t("table_data.sort_column")}
          className="h-7 w-44 text-xs"
          value={sortColumn}
          onChange={(e) => setSortColumn(e.target.value)}
        >
          <option value="">{t("table_data.default_order")}</option>
          {columns.map((c) => (
            <option key={c} value={c}>
              {c}
            </option>
          ))}
        </NativeSelect>
        <NativeSelect
          aria-label={t("table_data.sort_direction")}
          className="h-7 w-28 text-xs"
          value={desc ? "desc" : "asc"}
          disabled={!sortColumn}
          onChange={(e) => setDesc(e.target.value === "desc")}
        >
          <option value="asc">{t("table_data.asc")}</option>
          <option value="desc">{t("table_data.desc")}</option>
        </NativeSelect>
        <span className="ml-2 font-mono text-muted-foreground">{t("table_data.where")}</span>
        <WhereInput
          label={t("table_data.raw_where")}
          placeholder={t("table_data.raw_where_placeholder")}
          className="min-w-48 flex-1"
          value={rawWhere}
          onChange={setRawWhere}
          onSubmit={(text) => {
            setRawWhere(text);
            if (!disabled) apply(text);
          }}
          columns={columns}
          kind={kind}
        />
        <Button type="submit" size="sm" className="h-7 px-2 text-xs" disabled={disabled} title={disabled ? disabledHint : undefined}>
          <Filter className="size-3" aria-hidden />
          {t("table_data.apply_filters")}
        </Button>
      </div>
    </form>
  );
}
