import { type GridCell, GridCellKind } from "@glideapps/glide-data-grid";
import type { DataSourceKind, IpcValue, TableRef_Serialize } from "@/ipc/bindings";

/** Text colour of `NULL` in the grid (gray, readable on light and dark). */
export const NULL_TEXT_COLOR = "#9ca3af";

type Preview = Extract<IpcValue, { t: "text_preview" | "bytes_preview" }>;

/** A value the grid only has the start of (long text, large binary). */
export function isPreview(v: IpcValue): v is Preview {
  return v.t === "text_preview" || v.t === "bytes_preview";
}

/**
 * A value as text: what the grid shows and what editing starts from. A
 * preview is its start followed by "…"; `NULL` is the word.
 */
export function cellText(v: IpcValue): string {
  switch (v.t) {
    case "null":
      return "NULL";
    case "bool":
      return String(v.v);
    case "int":
      return String(v.v);
    case "float":
      return v.v === null ? "NaN" : String(v.v);
    case "text_preview":
      return `${v.v.preview}…`;
    case "bytes":
      return `0x${v.v.hex}`;
    case "bytes_preview":
      return `0x${v.v.hex}…`;
    case "array":
      return `[${v.v.map(cellText).join(", ")}]`;
    case "other":
      return v.v.text;
    default:
      return v.v;
  }
}

/** The text a cell editor starts with (empty for NULL). */
export function editText(v: IpcValue): string {
  return v.t === "null" ? "" : cellText(v);
}

export interface CellOptions {
  /** The cell may be edited in place (the grid's result is editable). */
  editable?: boolean;
  /** How a preview's full length is shown (default `"<n> B"`). */
  lengthLabel?: (len: number) => string;
}

const NUMERIC = new Set<IpcValue["t"]>(["int", "big_int", "float", "decimal"]);

/** A value that is never edited in place: previews (not the whole value) and binary data. */
export function opensInViewer(v: IpcValue): boolean {
  return isPreview(v) || v.t === "bytes";
}

/**
 * The Glide cell for a value. `NULL` is gray; a preview shows its start,
 * "…" and the full length; previews and binary values are never edited in
 * place (typed text would be stored as its characters' bytes): double-click
 * opens the viewer, where binary values can only be set to NULL. A boolean
 * is a read-only checkbox (edit it as text).
 */
export function toGridCell(v: IpcValue, opts: CellOptions = {}): GridCell {
  const editable = opts.editable === true;
  if (v.t === "bool") {
    return { kind: GridCellKind.Boolean, data: v.v, readonly: true, allowOverlay: false, copyData: String(v.v) };
  }
  if (isPreview(v)) {
    const label = opts.lengthLabel ?? ((n: number) => `${n} B`);
    return {
      kind: GridCellKind.Text,
      data: "",
      displayData: `${cellText(v)} (${label(v.v.len)})`,
      readonly: true,
      allowOverlay: false,
      cursor: "zoom-in",
    };
  }
  if (v.t === "null") {
    return {
      kind: GridCellKind.Text,
      data: "",
      displayData: "NULL",
      readonly: !editable,
      allowOverlay: true,
      copyData: "NULL",
      themeOverride: { textDark: NULL_TEXT_COLOR },
    };
  }
  const text = cellText(v);
  if (v.t === "bytes") {
    return { kind: GridCellKind.Text, data: text, displayData: text, readonly: true, allowOverlay: false, copyData: text, cursor: "zoom-in" };
  }
  return {
    kind: GridCellKind.Text,
    data: text,
    displayData: text,
    readonly: !editable,
    allowOverlay: true,
    copyData: text,
    ...(NUMERIC.has(v.t) ? { contentAlign: "right" as const } : {}),
  };
}

/** `name` quoted as an identifier of the dialect. */
export function quoteIdent(name: string, kind: DataSourceKind): string {
  return kind === "MySql" ? `\`${name.replaceAll("`", "``")}\`` : `"${name.replaceAll('"', '""')}"`;
}

/** `db`.`table` (MySQL) or "schema"."table" (Postgres). */
export function qualifiedName(table: TableRef_Serialize, kind: DataSourceKind): string {
  const owner = kind === "MySql" ? table.database : table.schema;
  return owner ? `${quoteIdent(owner, kind)}.${quoteIdent(table.name, kind)}` : quoteIdent(table.name, kind);
}

function stringLiteral(s: string, kind: DataSourceKind): string {
  const quoted = s.replaceAll("'", "''");
  if (!s.includes("\\")) return `'${quoted}'`;
  return kind === "MySql" ? `'${quoted.replaceAll("\\", "\\\\")}'` : `E'${quoted.replaceAll("\\", "\\\\")}'`;
}

const PLAIN_NUMBER = /^[+-]?(\d+\.?\d*|\.\d+)$/;

/**
 * A value as a SQL literal, for "copy as INSERT" only: the text goes to the
 * clipboard and is never executed by the app. A preview cannot be copied
 * whole: it becomes `NULL` with a comment saying so.
 */
export function toSqlLiteral(v: IpcValue, kind: DataSourceKind): string {
  switch (v.t) {
    case "null":
      return "NULL";
    case "bool":
      return kind === "MySql" ? (v.v ? "1" : "0") : v.v ? "TRUE" : "FALSE";
    case "int":
      return String(v.v);
    case "float":
      return v.v === null ? "NULL" : String(v.v);
    case "big_int":
    case "decimal":
      return PLAIN_NUMBER.test(v.v) ? v.v : stringLiteral(v.v, kind);
    case "bytes":
      return kind === "MySql" ? `X'${v.v.hex.toUpperCase()}'` : `E'\\\\x${v.v.hex}'::bytea`;
    case "text_preview":
    case "bytes_preview":
      return `NULL /* ${v.v.len} B not copied */`;
    case "array":
      return kind === "Postgres" ? `ARRAY[${v.v.map((x) => toSqlLiteral(x, kind)).join(", ")}]` : stringLiteral(cellText(v), kind);
    case "other":
      return stringLiteral(v.v.text, kind);
    default:
      return stringLiteral(v.v, kind);
  }
}

/** One `INSERT` per row, for the clipboard. `table` is already quoted. */
export function rowsToInsert(table: string, columns: string[], rows: IpcValue[][], kind: DataSourceKind): string {
  const cols = columns.map((c) => quoteIdent(c, kind)).join(", ");
  return rows
    .map((row) => `INSERT INTO ${table} (${cols}) VALUES (${row.map((v) => toSqlLiteral(v, kind)).join(", ")});`)
    .join("\n");
}

function tsvField(text: string): string {
  return /[\t\n\r"]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

/** Rows as tab-separated text (spreadsheets paste it as cells); NULL is an empty field. With `header`, a first row of column names. */
export function rowsToTsv(rows: IpcValue[][], header?: string[]): string {
  const lines = rows.map((row) => row.map((v) => (v.t === "null" ? "" : tsvField(cellText(v)))).join("\t"));
  return (header ? [header.map(tsvField).join("\t"), ...lines] : lines).join("\n");
}
