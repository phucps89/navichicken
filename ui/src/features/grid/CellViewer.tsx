import { useQuery } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";
import type { CellInput, IpcFullValue, IpcValue } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { editText, isPreview } from "./cellContent";
import type { TemporalKind } from "./temporal";
import { TemporalInput } from "./TemporalInput";
import { codeInputProps } from "@/lib/codeInput";

/** Bytes of a binary value shown as hex (the rest is only counted). */
const HEX_SHOWN = 64 * 1024;

/** The cell the viewer shows. */
export interface ViewerTarget {
  /** Unique per grid and cell (the query key of the full value). */
  key: string;
  column: string;
  /** The value as the grid has it (maybe a preview). */
  value: IpcValue;
  /** A pending change of the cell, shown instead of `value`. */
  pending?: CellInput;
  /** Loads the whole value (`fetch_cell`); needed for previews. */
  load?: () => Promise<IpcFullValue>;
  /** The user may change the value here. */
  editable: boolean;
  /** A date / time column: edited with the picker (`TemporalInput`). */
  temporal?: TemporalKind | null;
}

function base64ToHex(base64: string, maxBytes: number): string {
  const bin = atob(base64);
  let hex = "";
  for (let i = 0; i < Math.min(bin.length, maxBytes); i++) hex += bin.charCodeAt(i).toString(16).padStart(2, "0");
  return hex;
}

type Shown = { kind: "text"; text: string } | { kind: "bytes"; hex: string; len: number } | { kind: "null" };

function shownOf(target: ViewerTarget, full: IpcFullValue | undefined): Shown | null {
  if (target.pending) return target.pending.t === "null" ? { kind: "null" } : { kind: "text", text: target.pending.v };
  if (isPreview(target.value)) {
    if (!full) return null;
    if (full.t === "text") return { kind: "text", text: full.v };
    if (full.t === "bytes") return { kind: "bytes", hex: base64ToHex(full.v.base64, HEX_SHOWN), len: full.v.len };
    return { kind: "text", text: editText(full.v) };
  }
  if (target.value.t === "null") return { kind: "null" };
  if (target.value.t === "bytes") return { kind: "bytes", hex: target.value.v.hex, len: target.value.v.hex.length / 2 };
  return { kind: "text", text: editText(target.value) };
}

/**
 * The whole value of a cell: long text and large binaries reach the grid
 * only as previews, so the full value is loaded here (`fetch_cell`). When
 * the grid is editable the text can be changed (it is then the whole new
 * value) or set to NULL. Binary values can only be set to NULL here.
 */
export function CellViewer({
  target,
  onSave,
  onClose,
}: {
  target: ViewerTarget | null;
  onSave: (value: CellInput) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={target !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent className="max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t("grid.viewer.title", { column: target?.column ?? "" })}</DialogTitle>
          <DialogDescription>{target?.editable ? t("grid.viewer.edit_hint") : t("grid.viewer.read_hint")}</DialogDescription>
        </DialogHeader>
        {target ? <ViewerBody key={target.key} target={target} onSave={onSave} onClose={onClose} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function ViewerBody({ target, onSave, onClose }: { target: ViewerTarget; onSave: (v: CellInput) => void; onClose: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const needsLoad = !target.pending && isPreview(target.value) && target.load !== undefined;
  const full = useQuery({
    queryKey: ["cell-full", target.key],
    queryFn: () => target.load!(),
    enabled: needsLoad,
    gcTime: 0,
    staleTime: Infinity,
  });
  const shown = shownOf(target, full.data);
  if (full.error) {
    return (
      <p role="alert" className="text-sm text-destructive">
        {errorText(full.error)}
      </p>
    );
  }
  if (!shown) {
    return (
      <p className="flex items-center gap-2 text-sm text-muted-foreground">
        <Loader2 className="size-4 animate-spin" aria-hidden />
        {t("grid.viewer.loading")}
      </p>
    );
  }
  return (
    <ViewerEditor
      shown={shown}
      editable={target.editable}
      temporal={target.temporal ?? null}
      original={target.value.t === "null" || isPreview(target.value) ? undefined : editText(target.value)}
      onSave={onSave}
      onClose={onClose}
    />
  );
}

function ViewerEditor({
  shown,
  editable,
  temporal,
  original,
  onSave,
  onClose,
}: {
  shown: Shown;
  editable: boolean;
  temporal: TemporalKind | null;
  /** The server's value as text (keeps its time zone offset for the picker). */
  original?: string;
  onSave: (v: CellInput) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const initial = shown.kind === "text" ? shown.text : "";
  const [draft, setDraft] = useState(initial);
  const textEditable = editable && shown.kind !== "bytes";
  return (
    <>
      {shown.kind === "bytes" ? (
        <div className="grid gap-1">
          <p className="text-xs text-muted-foreground">{t("grid.viewer.bytes", { count: shown.len })}</p>
          <pre className="max-h-96 overflow-auto rounded border p-2 font-mono text-xs break-all whitespace-pre-wrap">
            {shown.hex}
            {shown.len * 2 > shown.hex.length ? "…" : null}
          </pre>
        </div>
      ) : temporal && textEditable ? (
        <TemporalInput
          kind={temporal}
          label={t("grid.viewer.value")}
          value={draft}
          original={original}
          onChange={setDraft}
        />
      ) : (
        <Textarea
          {...codeInputProps}
          aria-label={t("grid.viewer.value")}
          className="h-80 font-mono text-xs"
          value={draft}
          placeholder={shown.kind === "null" ? "NULL" : undefined}
          readOnly={!textEditable}
          onChange={(e) => setDraft(e.target.value)}
        />
      )}
      <p className="text-xs text-muted-foreground">
        {shown.kind === "text" ? t("grid.viewer.chars", { count: shown.text.length }) : null}
        {shown.kind === "null" ? t("grid.viewer.is_null") : null}
      </p>
      <DialogFooter>
        {shown.kind === "text" ? (
          <Button type="button" variant="outline" onClick={() => void navigator.clipboard.writeText(shown.text)}>
            {t("grid.copy")}
          </Button>
        ) : null}
        {editable ? (
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              onSave({ t: "null" });
              onClose();
            }}
          >
            {t("grid.set_null")}
          </Button>
        ) : null}
        {textEditable ? (
          <Button
            type="button"
            disabled={shown.kind === "text" && draft === initial}
            onClick={() => {
              onSave({ t: "text", v: draft });
              onClose();
            }}
          >
            {t("grid.viewer.apply")}
          </Button>
        ) : (
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
        )}
      </DialogFooter>
    </>
  );
}
