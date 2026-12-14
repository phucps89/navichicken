import "@glideapps/glide-data-grid/dist/index.css";
import { CompactSelection, DataEditor, type GridCell, GridCellKind, type GridColumn, type GridSelection, type Item } from "@glideapps/glide-data-grid";
import { useCallback, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";
import { cellText, NULL_TEXT_COLOR } from "@/features/grid/cellContent";
import { DARK_THEME, markerTheme, markerWidth } from "@/features/grid/gridTheme";
import { useDark } from "@/features/grid/ResultGrid";
import { commands, type DocPage_Serialize, type DocRow_Serialize, type DocTarget, type DocWrite_Deserialize, type IpcValue } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { codeInputProps } from "@/lib/codeInput";
import { errorCode, type WriteResult, WritePreview } from "./DocumentDialog";
import { editTextOf, ejsonToShell, type EjsonValue, fieldOf, parseEditText, parseEjson, replaceTopLevelValue } from "./ejsonDisplay";

const ITALIC = "italic 13px";

/** A missing field: blank, set apart from an empty string by its italic style. */
const MISSING_CELL: GridCell = { kind: GridCellKind.Text, data: "", displayData: "", readonly: true, allowOverlay: false, themeOverride: { baseFontStyle: ITALIC } };

/** A nested value summarised: `{…}` for a document, `[n]` for an array of n elements. */
function nestedText(json: string): string {
  if (json.trimStart().startsWith("[")) {
    try {
      return `[${(JSON.parse(json) as unknown[]).length}]`;
    } catch {
      return "[…]";
    }
  }
  return "{…}";
}

/** The grid cell of one document field (as the backend flattened it). */
export function docCell(v: IpcValue): GridCell {
  if (v.t === "other" && v.v.type_name === "missing") return MISSING_CELL;
  if (v.t === "null") {
    return { kind: GridCellKind.Text, data: "", displayData: "null", readonly: true, allowOverlay: false, copyData: "null", themeOverride: { textDark: NULL_TEXT_COLOR, baseFontStyle: ITALIC } };
  }
  const text = v.t === "json" ? nestedText(v.v) : v.t === "text_preview" || v.t === "bytes_preview" ? `${cellText(v)} (${v.v.len} B)` : cellText(v);
  const numeric = v.t === "int" || v.t === "big_int" || v.t === "float" || v.t === "decimal";
  return { kind: GridCellKind.Text, data: text, displayData: text, readonly: true, allowOverlay: false, copyData: text, ...(numeric ? { contentAlign: "right" as const } : {}) };
}

/**
 * The value a cell holds, as canonical Extended JSON, when it can be edited
 * in place (a string, Int32, Int64, double, Decimal128, boolean or date of a
 * document with an `_id`); `undefined` otherwise. With the document inline
 * (`ejson`) its own value is used; without, only cells whose type the grid
 * value says for sure (a whole string, boolean, double, Decimal128, Int64
 * beyond 2^53, date): a small integer could be an Int32 or an Int64.
 */
function editableValue(row: DocRow_Serialize, key: string, cell: IpcValue | undefined, doc: () => EjsonValue | null): unknown {
  if (key === "_id" || row.id === null || !cell || (cell.t === "other" && cell.v.type_name === "missing")) return undefined;
  if (row.ejson !== null) {
    const v = fieldOf(doc(), key);
    return editTextOf(v) === null ? undefined : v;
  }
  switch (cell.t) {
    case "text":
    case "bool":
      return cell.v;
    case "float":
      return cell.v === null ? undefined : new Map([["$numberDouble", String(cell.v)]]);
    case "decimal":
      return new Map([["$numberDecimal", cell.v]]);
    case "big_int":
      return new Map([["$numberLong", cell.v]]);
    case "timestamp": {
      const ms = Date.parse(cell.v);
      const v = new Map([["$date", new Map([["$numberLong", String(ms)]])]]);
      return Number.isNaN(ms) || editTextOf(v) === null ? undefined : v;
    }
    default:
      return undefined;
  }
}

/** Inline documents, read once each (with their field order). */
const inlineDocs = new WeakMap<DocRow_Serialize, EjsonValue | null>();

/** The document of a row that came inline (`ejson`); `null` when it did not (or cannot be read). */
function inlineDocument(row: DocRow_Serialize | undefined): EjsonValue | null {
  if (!row?.ejson) return null;
  if (!inlineDocs.has(row)) {
    let doc: EjsonValue | null;
    try {
      doc = parseEjson(row.ejson);
    } catch {
      doc = null;
    }
    inlineDocs.set(row, doc);
  }
  return inlineDocs.get(row) ?? null;
}

/** A key a `SetFields` path cannot address (it would read as a path or an operator). */
const needsReplace = (key: string) => key.includes(".") || key.startsWith("$");

interface CellEdit {
  row: number;
  key: string;
  original: unknown;
}

/**
 * A page of documents in Glide Data Grid: one column per top-level key
 * (`_id` first, as the backend orders them), a missing field blank and
 * italic, `null` shown as such, nested values as `{…}` / `[n]`. Whole rows
 * are selected in the row-number margin.
 *
 * With `editable`, double-clicking a scalar cell edits it, keeping its type:
 * the change is a `SetFields` of that one field (`ejsonToShell` of the new
 * value). A top-level key containing `.` or starting with `$` cannot be a
 * field path: that edit replaces the whole document (`ReplaceById`) built
 * from the stored document (`ejson`, or `mongo_document_text` when it did
 * not come inline) with only that key's value changed, and sent with that
 * stored document as `expected`: the server replaces it only if nobody
 * changed it since (else `edit.affected_rows_mismatch`, and the page is read
 * again). Every edit is reviewed (the operation text) before `onWrite`
 * sends it.
 */
export function DocGrid({
  page,
  resultId,
  rowOffset,
  target,
  editable,
  selected,
  onSelectedChange,
  onWrite,
  label,
}: {
  page: DocPage_Serialize;
  resultId: string;
  /** Buffer index of the page's first document. */
  rowOffset: number;
  target: DocTarget;
  editable: boolean;
  /** Selected documents (indexes in the page). */
  selected: number[];
  onSelectedChange: (rows: number[]) => void;
  onWrite: (op: DocWrite_Deserialize) => Promise<WriteResult>;
  label: string;
}) {
  const dark = useDark();
  const [current, setCurrent] = useState<GridSelection["current"]>(undefined);
  const [edit, setEdit] = useState<CellEdit | null>(null);
  const docOf = useCallback((row: number) => inlineDocument(page.rows[row]), [page]);

  const columns: GridColumn[] = useMemo(() => page.columns.map((name) => ({ title: name, id: name, width: name === "_id" ? 220 : 160 })), [page.columns]);
  const getCellContent = useCallback(([col, row]: Item): GridCell => {
    const v = page.rows[row]?.cells[col];
    return v ? docCell(v) : MISSING_CELL;
  }, [page]);
  const selection: GridSelection = useMemo(() => {
    let rows = CompactSelection.empty();
    for (const r of selected) rows = rows.add(r);
    return { columns: CompactSelection.empty(), rows, current };
  }, [selected, current]);

  return (
    <div role="region" aria-label={label} className="relative h-full min-h-0">
      <DataEditor
        columns={columns}
        rows={page.rows.length}
        getCellContent={getCellContent}
        getCellsForSelection
        gridSelection={selection}
        onGridSelectionChange={(next) => {
          setCurrent(next.current);
          onSelectedChange(next.rows.toArray());
        }}
        rowSelect="multi"
        rowSelectionMode="auto"
        onCellActivated={([col, row]) => {
          const doc = page.rows[row];
          const key = page.columns[col];
          if (!editable || !doc || key === undefined) return;
          const original = editableValue(doc, key, doc.cells[col], () => docOf(row));
          if (original !== undefined) setEdit({ row, key, original });
        }}
        rowMarkers={{ kind: "clickable-number", width: markerWidth(page.rows.length), theme: markerTheme(dark) }}
        smoothScrollX
        smoothScrollY
        width="100%"
        height="100%"
        theme={dark ? DARK_THEME : undefined}
      />
      {edit ? (
        <CellEditDialog
          edit={edit}
          row={page.rows[edit.row]!}
          doc={() => docOf(edit.row)}
          index={rowOffset + edit.row}
          resultId={resultId}
          target={target}
          onWrite={onWrite}
          onClose={() => setEdit(null)}
        />
      ) : null}
    </div>
  );
}

type Step = { kind: "edit" } | { kind: "review"; op: DocWrite_Deserialize } | { kind: "saving"; op: DocWrite_Deserialize };

/** The new value of one cell, then the review of the write it makes. */
function CellEditDialog({
  edit,
  row,
  doc,
  index,
  resultId,
  target,
  onWrite,
  onClose,
}: {
  edit: CellEdit;
  row: DocRow_Serialize;
  doc: () => EjsonValue | null;
  index: number;
  resultId: string;
  target: DocTarget;
  onWrite: (op: DocWrite_Deserialize) => Promise<WriteResult>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [text, setText] = useState(() => editTextOf(edit.original) ?? "");
  const [step, setStep] = useState<Step>({ kind: "edit" });
  const [problem, setProblem] = useState<{ message: string; final: boolean } | null>(null);
  const [busy, setBusy] = useState(false);
  const parsed = parseEditText(edit.original, text);
  const unchanged = parsed.ok && ejsonToShell(parsed.value, false) === ejsonToShell(edit.original, false);

  /** The write of the new value (the whole document when the key cannot be a path). */
  const buildOp = async (value: unknown): Promise<DocWrite_Deserialize | null> => {
    const id = row.id!;
    const valueText = ejsonToShell(value, false);
    if (!needsReplace(edit.key)) return { t: "set_fields", v: { id, set: [[edit.key, valueText]], unset: [] } };
    const inline = doc();
    if (inline instanceof Map) {
      const replaced = new Map(inline);
      replaced.set(edit.key, value as EjsonValue);
      // Replaced only while the stored document is still the one shown (`ejson`).
      return { t: "replace_by_id", v: { id, document: ejsonToShell(replaced, true), expected: row.ejson } };
    }
    let stored: string;
    try {
      stored = await call(commands.mongoDocumentText(resultId, index));
    } catch (e) {
      setProblem(
        errorCode(e) === "mongo.json_invalid" ? { message: t("mongo.doc.not_editable_as_text"), final: true } : { message: errorText(e), final: true },
      );
      return null;
    }
    try {
      return { t: "replace_by_id", v: { id, document: replaceTopLevelValue(stored, edit.key, valueText), expected: stored } };
    } catch {
      setProblem({ message: t("mongo.grid.cannot_replace"), final: true });
      return null;
    }
  };

  const review = async () => {
    if (!parsed.ok) return;
    setProblem(null);
    setBusy(true);
    const op = await buildOp(parsed.value);
    setBusy(false);
    if (op) setStep({ kind: "review", op });
  };

  const save = async (op: DocWrite_Deserialize) => {
    setProblem(null);
    setStep({ kind: "saving", op });
    const result = await onWrite(op);
    if (result.kind === "done") {
      onClose();
      return;
    }
    if (result.kind === "error") setProblem({ message: errorText(result.error), final: false });
    setStep({ kind: "review", op });
  };

  const invalid = parsed.ok ? null : t(`mongo.grid.invalid.${parsed.error}`);
  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent className="sm:max-w-2xl" aria-describedby={undefined}>
        <DialogHeader>
          <DialogTitle>{t("mongo.grid.edit_title", { field: edit.key })}</DialogTitle>
        </DialogHeader>
        {step.kind === "edit" ? (
          <div className="grid gap-1">
            <Textarea
              aria-label={t("mongo.grid.value")}
              value={text}
              onChange={(e) => setText(e.target.value)}
              aria-invalid={invalid !== null}
              className="font-mono"
              {...codeInputProps}
            />
            {invalid ? (
              <p role="alert" className="text-xs text-destructive">
                {invalid}
              </p>
            ) : null}
          </div>
        ) : (
          <WritePreview target={target} op={step.op} />
        )}
        {problem ? (
          <p role="alert" className="text-sm text-destructive">
            {problem.message}
          </p>
        ) : null}
        <DialogFooter>
          {step.kind === "edit" ? (
            <>
              <Button type="button" variant="outline" onClick={onClose}>
                {t("common.cancel")}
              </Button>
              <Button type="button" disabled={!parsed.ok || unchanged || busy || problem?.final === true} onClick={() => void review()}>
                {t("mongo.write.review")}
              </Button>
            </>
          ) : (
            <>
              <Button type="button" variant="outline" disabled={step.kind === "saving"} onClick={() => setStep({ kind: "edit" })}>
                {t("mongo.write.back")}
              </Button>
              <Button type="button" disabled={step.kind === "saving"} onClick={() => void save(step.op)}>
                {t("mongo.write.save")}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
